//! Tauri v2 desktop shell entrypoints, shared engine state, IPC commands,
//! system tray, global shortcuts, and embedded Axum server orchestration for KlipDeck.

mod health;
mod ptt;
mod shortcuts;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use klipdeck_audio::backend::{AudioBackend, AudioBackendConfig, WatchdogStatus};
use klipdeck_audio::clipper::LiveClipper;
use klipdeck_audio::decoder::{
    load_clip_header, start_tail_stream, CachedClipHeader, TailStreamHandle,
};
use klipdeck_audio::mixer::{
    db_to_linear, hash_id, sanitize_bus_gain_db, sanitize_ducking_db, AudioMixer, MixerCommand,
    RetiredVoiceResources, TriggerVoicePayload, DEFAULT_DUCKING_DB,
};
use klipdeck_audio::INTERNAL_SAMPLE_RATE_HZ;
use klipdeck_core::db::Database;
use klipdeck_core::pack::{export_pack, import_pack};
use klipdeck_core::protocol::{
    Board, BoardProfile, BusGainState, BusId, ClientCommand, PadBus, PadCategory, PadRuntimeState,
    PlayMode, ServerEvent, SoundPad, WatchdogState,
};
use klipdeck_core::DEFAULT_SERVER_PORT;
use klipdeck_server::{
    build_pairing_qr_bundle, check_adb_devices, sanitize_upload_filename, setup_adb_reverse,
    start_server, AdbBridgeReport, AdbBridgeStatus, AudioHealthSnapshot, ClipWaveformSnapshot,
    PairedDeviceInfo, RegisteredPadVoice, ServerConfig, ServerHandle, StateSyncSnapshot,
};
use ringbuf::traits::{Consumer as _, Split as _};
use ringbuf::{HeapCons, HeapRb};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tauri_plugin_global_shortcut::{Shortcut, ShortcutState};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, RwLock as AsyncRwLock};
use tracing::{debug, info, warn};

const SETTING_RNNOISE_ENABLED: &str = "rnnoise_enabled";
const SETTING_ACTIVE_PROFILE_ID: &str = "active_profile_id";
const SETTING_ACTIVE_BOARD_ID: &str = "active_board_id";
const SETTING_BUS_STATES: &str = "bus_states";
const SETTING_AUTO_DUCKING_ENABLED: &str = "auto_ducking_enabled";
const SETTING_DUCKING_ATTENUATION_DB: &str = "ducking_attenuation_db";
const SETTING_PTT_CONFIG: &str = "ptt_config";
const SETTING_AUTO_PROFILE_RULES: &str = "auto_profile_rules";

const EVENT_KLIPDECK: &str = "klipdeck://event";
const EVENT_IMPORT_PROGRESS: &str = "klipdeck://import-progress";

#[derive(Debug, Clone, Serialize)]
pub struct ClipSnapshotDto {
    pub clip_id: String,
    pub duration_ms: u64,
    pub peak_waveform: Vec<f32>,
    pub sample_rate_hz: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairingInfoDto {
    pub port: u16,
    pub token: String,
    pub lan_url: Option<String>,
    pub lan_qr_svg: Option<String>,
    pub usb_url: String,
    pub usb_qr_svg: String,
    pub vpn_detected: bool,
    pub vpn_interfaces: Vec<String>,
    pub vpn_warning: Option<String>,
    pub active_clients: usize,
    pub adb_status: AdbBridgeStatus,
    pub adb_message: String,
    pub token_consumed: bool,
    pub paired_devices: Vec<PairedDeviceInfo>,
}

#[derive(Debug, Clone, Serialize)]
struct ImportProgressPayload {
    file_path: String,
    pad_id: Option<String>,
    stage: &'static str,
    progress: f32,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct ActivePadPlayback {
    pad_id: String,
    bus: PadBus,
    choke_group: Option<String>,
    mode: PlayMode,
    duration_ms: u64,
    started_at_ms: u64,
    started_instant: Instant,
}

impl ActivePadPlayback {
    fn to_runtime_state(&self) -> PadRuntimeState {
        let elapsed_ms = self.started_instant.elapsed().as_millis() as u64;
        let position_ms = if self.duration_ms > 0 {
            if self.mode == PlayMode::Loop {
                elapsed_ms % self.duration_ms
            } else {
                elapsed_ms.min(self.duration_ms)
            }
        } else {
            elapsed_ms
        };
        PadRuntimeState {
            pad_id: self.pad_id.clone(),
            is_playing: true,
            position_ms,
            duration_ms: self.duration_ms,
            started_at_ms: self.started_at_ms,
        }
    }
}

struct ActiveTailEntry {
    pad_id: String,
    handle: TailStreamHandle,
}

struct RuntimeEngineState {
    profiles: Vec<BoardProfile>,
    active_profile_id: String,
    active_board_id: String,
    bus_states: Vec<BusGainState>,
    auto_ducking_enabled: bool,
    ducking_attenuation_db: f32,
    rnnoise_enabled: bool,
    active_pads: Vec<ActivePadPlayback>,
    header_cache: HashMap<String, CachedClipHeader>,
    health: AudioHealthSnapshot,
}

impl RuntimeEngineState {
    fn to_state_sync_snapshot(&self, ducking_active: bool) -> StateSyncSnapshot {
        StateSyncSnapshot {
            profiles: self.profiles.clone(),
            active_profile_id: self.active_profile_id.clone(),
            active_board_id: self.active_board_id.clone(),
            bus_states: self.bus_states.clone(),
            auto_ducking_enabled: self.auto_ducking_enabled,
            ducking_active,
            active_pads: self
                .active_pads
                .iter()
                .map(ActivePadPlayback::to_runtime_state)
                .collect(),
        }
    }

    fn find_pad(&self, pad_id: &str) -> Option<&SoundPad> {
        self.profiles
            .iter()
            .flat_map(|p| p.boards.iter())
            .flat_map(|b| b.pads.iter())
            .find(|pad| pad.id == pad_id)
    }

    fn active_board_pad_ids(&self) -> Vec<String> {
        self.profiles
            .iter()
            .flat_map(|p| p.boards.iter())
            .filter(|b| b.id == self.active_board_id)
            .flat_map(|b| b.pads.iter())
            .map(|p| p.id.clone())
            .collect()
    }

    fn active_sfx_voice_count(&self) -> usize {
        self.active_pads
            .iter()
            .filter(|p| p.bus == PadBus::Sfx)
            .count()
    }
}

struct PlatformBackendHandle {
    #[cfg(target_os = "linux")]
    inner: klipdeck_audio::linux_pipewire::PipeWireBackend,
    #[cfg(target_os = "windows")]
    inner: klipdeck_audio::windows_wasapi::WasapiBackend,
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    _phantom: (),
    started: bool,
}

impl PlatformBackendHandle {
    fn stop_cleanly(&mut self) {
        if !self.started {
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            if let Err(err) = self.inner.stop() {
                debug!("audio backend stop returned: {err}");
            }
        }
        self.started = false;
    }

    fn watchdog_status(&self) -> WatchdogStatus {
        if !self.started {
            return WatchdogStatus::FallbackDummyClock;
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            self.inner.watchdog_status()
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            WatchdogStatus::FallbackDummyClock
        }
    }

    fn silent_zero_mic_detected(&self) -> bool {
        if !self.started {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            self.inner.silent_zero_mic_detected()
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            false
        }
    }

    fn probe_health_inputs(
        &self,
        selected_input_device_id: Option<String>,
        backend_error: Option<String>,
    ) -> health::HealthCheckInputs {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let mut inputs = health::probe_backend_inputs(
                &self.inner,
                selected_input_device_id,
                backend_error,
            );
            if !self.started {
                inputs.watchdog_state = WatchdogState::FallbackDummyClock;
            }
            inputs
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            health::HealthCheckInputs {
                platform: health::TargetPlatform::current(),
                selected_input_device_id,
                watchdog_state: WatchdogState::FallbackDummyClock,
                silent_zero_mic_detected: false,
                backend_error,
                ..health::HealthCheckInputs::default()
            }
        }
    }
}

pub struct AppState {
    app_data_dir: PathBuf,
    audio_dir: PathBuf,
    clips_dir: PathBuf,
    exports_dir: PathBuf,
    packs_dir: PathBuf,
    db: StdMutex<Database>,
    clipper: AsyncMutex<LiveClipper>,
    mixer_cmd_tx: mpsc::Sender<MixerCommand>,
    telemetry: Arc<klipdeck_audio::mixer::MixerTelemetry>,
    retired_rx: StdMutex<HeapCons<RetiredVoiceResources>>,
    engine: AsyncRwLock<RuntimeEngineState>,
    active_tails: AsyncMutex<Vec<ActiveTailEntry>>,
    server: AsyncMutex<Option<ServerHandle>>,
    backend: StdMutex<PlatformBackendHandle>,
    ptt_engine: StdMutex<ptt::PttEngine>,
    auto_profile_matcher: StdMutex<ptt::AutoProfileMatcher>,
    shortcut_settings: StdMutex<shortcuts::ShortcutSettings>,
    shortcut_recording_mode: AtomicBool,
    shortcut_issues: StdMutex<Vec<shortcuts::ShortcutRegistrationIssue>>,
    shortcut_map: StdMutex<HashMap<u32, shortcuts::ShortcutAction>>,
    pressed_shortcuts: StdMutex<HashSet<u32>>,
    global_shortcuts_available: AtomicBool,
    tray_toggle_item: StdMutex<Option<MenuItem<tauri::Wry>>>,
    tray_icon: StdMutex<Option<TrayIcon<tauri::Wry>>>,
    forwarder_shutdown_tx: watch::Sender<bool>,
    background_tasks: StdMutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
    cleaned_up: AtomicBool,
}

impl AppState {
    fn now_epoch_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0)
    }

    fn generate_id(prefix: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{nanos:x}-{seq}")
    }

    fn send_mixer_cmd(&self, cmd: MixerCommand) {
        if let Err(err) = self.mixer_cmd_tx.try_send(cmd) {
            warn!("mixer command channel full or closed: {err}");
        }
    }

    fn drain_retired_resources(&self) {
        if let Ok(mut rx) = self.retired_rx.try_lock() {
            while let Some(res) = rx.try_pop() {
                drop(res);
            }
        }
    }

    fn sync_ptt_profile(&self, profile_id: &str) {
        if let Ok(mut ptt) = self.ptt_engine.lock() {
            ptt.set_active_profile(Some(profile_id.to_string()), Instant::now());
        }
    }

    fn sync_ptt_sfx_voices(&self, active_sfx_count: usize) {
        if let Ok(mut ptt) = self.ptt_engine.lock() {
            ptt.set_active_sfx_voices(active_sfx_count, Instant::now());
        }
    }

    fn force_release_ptt(&self) {
        if let Ok(mut ptt) = self.ptt_engine.lock() {
            ptt.set_active_sfx_voices(0, Instant::now());
            let _ = ptt.force_release();
        }
    }

    async fn emit_and_broadcast(&self, app: &AppHandle, event: ServerEvent) {
        if let Some(handle) = self.server.lock().await.as_ref() {
            handle.broadcast_event(event.clone());
        }
        if let Err(err) = app.emit(EVENT_KLIPDECK, &event) {
            debug!("failed to emit {EVENT_KLIPDECK} to webview: {err}");
        }
    }

    async fn sync_state_and_emit(&self, app: &AppHandle) {
        let ducking_active = self.telemetry.ducking_active.load(Ordering::Acquire);
        let snapshot = {
            let guard = self.engine.read().await;
            guard.to_state_sync_snapshot(ducking_active)
        };
        let event = snapshot.to_server_event();
        if let Some(handle) = self.server.lock().await.as_ref() {
            handle.sync_state(snapshot);
        }
        if let Err(err) = app.emit(EVENT_KLIPDECK, &event) {
            debug!("failed to emit StateSync to webview: {err}");
        }
    }

    fn current_audio_health_snapshot(&self, base: &AudioHealthSnapshot) -> AudioHealthSnapshot {
        let mut snap = base.clone();
        if let Ok(backend) = self.backend.lock() {
            snap.watchdog_state = backend.watchdog_status().into();
            snap.silent_zero_mic_detected = backend.silent_zero_mic_detected();
        }
        snap.sample_rate_hz = INTERNAL_SAMPLE_RATE_HZ;
        snap
    }

    async fn refresh_profiles_from_db(&self) -> Result<Vec<BoardProfile>, String> {
        let profiles = {
            let db = self.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            db.list_profiles().map_err(|e| e.to_string())?
        };
        let active_profile_id = {
            let mut engine = self.engine.write().await;
            engine.profiles = profiles.clone();
            if !profiles.iter().any(|p| p.id == engine.active_profile_id) {
                engine.active_profile_id = profiles.first().map(|p| p.id.clone()).unwrap_or_default();
            }
            let active_profile = profiles
                .iter()
                .find(|p| p.id == engine.active_profile_id);
            let board_valid = active_profile
                .map(|p| p.boards.iter().any(|b| b.id == engine.active_board_id))
                .unwrap_or(false);
            if !board_valid {
                engine.active_board_id = active_profile
                    .and_then(|p| p.boards.first().map(|b| b.id.clone()))
                    .unwrap_or_default();
            }
            engine.active_profile_id.clone()
        };
        self.sync_ptt_profile(&active_profile_id);
        Ok(profiles)
    }

    async fn prewarm_active_board_headers(&self) {
        let pads_to_load: Vec<SoundPad> = {
            let engine = self.engine.read().await;
            engine
                .profiles
                .iter()
                .filter(|p| p.id == engine.active_profile_id)
                .flat_map(|p| p.boards.iter())
                .filter(|b| b.id == engine.active_board_id)
                .flat_map(|b| b.pads.iter())
                .filter(|pad| !engine.header_cache.contains_key(&pad.id))
                .cloned()
                .collect()
        };

        let mut loaded: Vec<(String, CachedClipHeader)> = Vec::new();
        for pad in pads_to_load {
            let path = PathBuf::from(&pad.file_path);
            if !path.is_file() {
                continue;
            }
            if let Ok(Ok(header)) = tokio::task::spawn_blocking(move || load_clip_header(&path)).await
            {
                loaded.push((pad.id, header));
            }
        }

        if loaded.is_empty() {
            return;
        }

        let active_ids: Vec<String>;
        let server_voices: Vec<RegisteredPadVoice>;
        {
            let mut engine = self.engine.write().await;
            for (pad_id, header) in loaded {
                engine.header_cache.insert(pad_id, header);
            }
            active_ids = engine.active_board_pad_ids();
            // Evict headers not on the active board so idle RAM stays strictly <80 MB.
            engine
                .header_cache
                .retain(|pad_id, _| active_ids.iter().any(|id| id == pad_id));

            server_voices = engine
                .profiles
                .iter()
                .flat_map(|p| p.boards.iter())
                .filter(|b| b.id == engine.active_board_id)
                .flat_map(|b| b.pads.iter())
                .filter_map(|pad| {
                    engine.header_cache.get(&pad.id).map(|hdr| RegisteredPadVoice {
                        pad_id: pad.id.clone(),
                        choke_group: pad.choke_group.clone(),
                        bus: pad.bus,
                        mode: pad.mode,
                        gain_linear: db_to_linear(pad.lufs_gain_db + pad.user_gain_db),
                        header_interleaved: Arc::clone(&hdr.header_interleaved),
                        total_frames: hdr.total_frames,
                        source_path: Some(hdr.source_path.clone()),
                        loop_start_frame: pad
                            .loop_start_ms
                            .map(|ms| ((ms as usize) * INTERNAL_SAMPLE_RATE_HZ as usize) / 1000),
                        loop_end_frame: pad
                            .loop_end_ms
                            .map(|ms| ((ms as usize) * INTERNAL_SAMPLE_RATE_HZ as usize) / 1000),
                    })
                })
                .collect();
        }

        if let Some(handle) = self.server.lock().await.as_ref() {
            for voice in server_voices {
                handle.register_pad_voice(voice);
            }
        }
    }

    async fn handle_client_command(&self, app: &AppHandle, cmd: ClientCommand) -> Result<(), String> {
        match cmd {
            ClientCommand::TriggerPad { pad_id } => self.exec_trigger_pad(app, pad_id).await,
            ClientCommand::ReleasePad { pad_id } => self.exec_release_pad(app, pad_id).await,
            ClientCommand::StopPad { pad_id } => self.exec_stop_pad(app, pad_id).await,
            ClientCommand::PanicStopAll => self.exec_panic_stop_all(app).await,
            ClientCommand::SetBusGain {
                bus,
                gain_db,
                muted,
            } => self.exec_set_bus_gain(app, bus, gain_db, muted).await,
            ClientCommand::SetAutoDucking {
                enabled,
                attenuation_db,
            } => {
                self.exec_set_auto_ducking(app, enabled, attenuation_db)
                    .await
            }
            ClientCommand::RequestClipSnapshot { duration_ms } => {
                let _ = self.exec_request_clip_snapshot(app, duration_ms).await?;
                Ok(())
            }
            ClientCommand::SaveTrimmedClip {
                start_ms,
                end_ms,
                title,
                board_id,
            } => {
                let _ = self
                    .exec_save_trimmed_clip(app, start_ms, end_ms, title, board_id)
                    .await?;
                Ok(())
            }
        }
    }

    async fn exec_trigger_pad(&self, app: &AppHandle, pad_id: String) -> Result<(), String> {
        let (pad, cached_opt) = {
            let engine = self.engine.read().await;
            let pad = engine
                .find_pad(&pad_id)
                .cloned()
                .ok_or_else(|| format!("pad '{pad_id}' not found"))?;
            let cached = engine.header_cache.get(&pad_id).cloned();
            (pad, cached)
        };

        let header = match cached_opt {
            Some(h) => h,
            None => {
                let path = PathBuf::from(&pad.file_path);
                let loaded = tokio::task::spawn_blocking(move || load_clip_header(&path))
                    .await
                    .map_err(|e| format!("header decode join error: {e}"))?
                    .map_err(|e| format!("failed to load audio file '{}': {e}", pad.file_path))?;
                let mut engine = self.engine.write().await;
                engine.header_cache.insert(pad.id.clone(), loaded.clone());
                loaded
            }
        };

        let mut stopped_events: Vec<ServerEvent> = Vec::new();
        let mut retired_tails: Vec<TailStreamHandle> = Vec::new();
        let mut toggled_off = false;
        let mut stop_tail_ids: Vec<String> = Vec::new();

        let post_stop_sfx_count = {
            let mut engine = self.engine.write().await;

            // Check choke group cut-offs
            if let Some(ref choke) = pad.choke_group {
                let mut kept = Vec::with_capacity(engine.active_pads.len());
                for active in engine.active_pads.drain(..) {
                    if active.choke_group.as_ref() == Some(choke) && active.pad_id != pad.id {
                        stop_tail_ids.push(active.pad_id.clone());
                        stopped_events.push(ServerEvent::PadProgress {
                            pad_id: active.pad_id,
                            is_playing: false,
                            position_ms: 0,
                            duration_ms: active.duration_ms,
                            started_at_ms: 0,
                        });
                    } else {
                        kept.push(active);
                    }
                }
                engine.active_pads = kept;
            }

            match pad.mode {
                PlayMode::Toggle => {
                    if engine.active_pads.iter().any(|p| p.pad_id == pad.id) {
                        toggled_off = true;
                        engine.active_pads.retain(|p| p.pad_id != pad.id);
                        stop_tail_ids.push(pad.id.clone());
                    }
                }
                PlayMode::Restart | PlayMode::Loop => {
                    engine.active_pads.retain(|p| p.pad_id != pad.id);
                    stop_tail_ids.push(pad.id.clone());
                }
                PlayMode::OneShot | PlayMode::Hold => {}
            }
            engine.active_sfx_voice_count()
        };

        if !stop_tail_ids.is_empty() {
            let mut tails = self.active_tails.lock().await;
            let mut kept_tails = Vec::with_capacity(tails.len());
            for tail in tails.drain(..) {
                if stop_tail_ids.iter().any(|id| id == &tail.pad_id) {
                    retired_tails.push(tail.handle);
                } else {
                    kept_tails.push(tail);
                }
            }
            *tails = kept_tails;
        }

        if !retired_tails.is_empty() {
            tokio::task::spawn_blocking(move || drop(retired_tails));
        }

        if toggled_off {
            self.send_mixer_cmd(MixerCommand::StopPad {
                pad_hash: hash_id(&pad.id),
            });
            self.sync_ptt_sfx_voices(post_stop_sfx_count);
            for ev in stopped_events {
                self.emit_and_broadcast(app, ev).await;
            }
            self.emit_and_broadcast(
                app,
                ServerEvent::PadProgress {
                    pad_id: pad.id,
                    is_playing: false,
                    position_ms: 0,
                    duration_ms: pad.duration_ms,
                    started_at_ms: 0,
                },
            )
            .await;
            self.sync_state_and_emit(app).await;
            return Ok(());
        }

        // Start disk tail stream off the audio thread if clip exceeds 64 KB header cache.
        let mut tail_consumer: Option<HeapCons<f32>> = None;
        let mut tail_handle_opt: Option<TailStreamHandle> = None;
        if header.has_tail() {
            let hdr_clone = header.clone();
            match tokio::task::spawn_blocking(move || start_tail_stream(&hdr_clone)).await {
                Ok(Ok(mut tail_handle)) => {
                    let (_, dummy_cons) = HeapRb::<f32>::new(1).split();
                    let real_cons = std::mem::replace(&mut tail_handle.consumer, dummy_cons);
                    tail_consumer = Some(real_cons);
                    tail_handle_opt = Some(tail_handle);
                }
                Ok(Err(err)) => {
                    warn!("tail stream failed for {}: {err}", pad.id);
                }
                Err(err) => {
                    warn!("tail stream spawn_blocking failed: {err}");
                }
            }
        }

        let tail_finished = tail_handle_opt.as_ref().map(|h| Arc::clone(&h.finished));
        let payload = TriggerVoicePayload {
            pad_hash: hash_id(&pad.id),
            choke_hash: pad.choke_group.as_deref().map(hash_id),
            bus: pad.bus,
            mode: pad.mode,
            gain_linear: db_to_linear(pad.lufs_gain_db + pad.user_gain_db),
            header_interleaved: Arc::clone(&header.header_interleaved),
            tail_consumer,
            tail_finished,
            loop_start_frame: pad
                .loop_start_ms
                .map(|ms| ((ms as usize) * INTERNAL_SAMPLE_RATE_HZ as usize) / 1000),
            loop_end_frame: pad
                .loop_end_ms
                .map(|ms| ((ms as usize) * INTERNAL_SAMPLE_RATE_HZ as usize) / 1000),
        };

        self.send_mixer_cmd(MixerCommand::TriggerVoice(payload));

        let started_at_ms = Self::now_epoch_ms();
        let active_sfx_count = {
            let mut engine = self.engine.write().await;
            engine.active_pads.push(ActivePadPlayback {
                pad_id: pad.id.clone(),
                bus: pad.bus,
                choke_group: pad.choke_group.clone(),
                mode: pad.mode,
                duration_ms: pad.duration_ms,
                started_at_ms,
                started_instant: Instant::now(),
            });
            engine.active_sfx_voice_count()
        };
        self.sync_ptt_sfx_voices(active_sfx_count);
        if let Some(handle) = tail_handle_opt {
            self.active_tails.lock().await.push(ActiveTailEntry {
                pad_id: pad.id.clone(),
                handle,
            });
        }

        for ev in stopped_events {
            self.emit_and_broadcast(app, ev).await;
        }
        self.emit_and_broadcast(
            app,
            ServerEvent::PadProgress {
                pad_id: pad.id,
                is_playing: true,
                position_ms: 0,
                duration_ms: pad.duration_ms,
                started_at_ms,
            },
        )
        .await;
        self.sync_state_and_emit(app).await;
        Ok(())
    }

    async fn exec_release_pad(&self, app: &AppHandle, pad_id: String) -> Result<(), String> {
        self.send_mixer_cmd(MixerCommand::ReleasePad {
            pad_hash: hash_id(&pad_id),
        });

        let mut stopped_duration: Option<u64> = None;
        let mut retired_tails = Vec::new();
        let active_sfx_count = {
            let mut engine = self.engine.write().await;
            let mut kept = Vec::with_capacity(engine.active_pads.len());
            for active in engine.active_pads.drain(..) {
                if active.pad_id == pad_id && active.mode == PlayMode::Hold {
                    stopped_duration = Some(active.duration_ms);
                } else {
                    kept.push(active);
                }
            }
            engine.active_pads = kept;
            engine.active_sfx_voice_count()
        };
        if stopped_duration.is_some() {
            self.sync_ptt_sfx_voices(active_sfx_count);
            let mut tails = self.active_tails.lock().await;
            let mut kept_tails = Vec::with_capacity(tails.len());
            for tail in tails.drain(..) {
                if tail.pad_id == pad_id {
                    retired_tails.push(tail.handle);
                } else {
                    kept_tails.push(tail);
                }
            }
            *tails = kept_tails;
        }

        if !retired_tails.is_empty() {
            tokio::task::spawn_blocking(move || drop(retired_tails));
        }

        if let Some(duration_ms) = stopped_duration {
            self.emit_and_broadcast(
                app,
                ServerEvent::PadProgress {
                    pad_id,
                    is_playing: false,
                    position_ms: 0,
                    duration_ms,
                    started_at_ms: 0,
                },
            )
            .await;
            self.sync_state_and_emit(app).await;
        }
        Ok(())
    }

    async fn exec_stop_pad(&self, app: &AppHandle, pad_id: String) -> Result<(), String> {
        self.send_mixer_cmd(MixerCommand::StopPad {
            pad_hash: hash_id(&pad_id),
        });

        let mut stopped_duration: Option<u64> = None;
        let mut retired_tails = Vec::new();
        let active_sfx_count = {
            let mut engine = self.engine.write().await;
            let mut kept = Vec::with_capacity(engine.active_pads.len());
            for active in engine.active_pads.drain(..) {
                if active.pad_id == pad_id {
                    stopped_duration = Some(active.duration_ms);
                } else {
                    kept.push(active);
                }
            }
            engine.active_pads = kept;
            engine.active_sfx_voice_count()
        };
        if stopped_duration.is_some() {
            self.sync_ptt_sfx_voices(active_sfx_count);
        }
        {
            let mut tails = self.active_tails.lock().await;
            let mut kept_tails = Vec::with_capacity(tails.len());
            for tail in tails.drain(..) {
                if tail.pad_id == pad_id {
                    retired_tails.push(tail.handle);
                } else {
                    kept_tails.push(tail);
                }
            }
            *tails = kept_tails;
        }

        if !retired_tails.is_empty() {
            tokio::task::spawn_blocking(move || drop(retired_tails));
        }

        if let Some(duration_ms) = stopped_duration {
            self.emit_and_broadcast(
                app,
                ServerEvent::PadProgress {
                    pad_id,
                    is_playing: false,
                    position_ms: 0,
                    duration_ms,
                    started_at_ms: 0,
                },
            )
            .await;
            self.sync_state_and_emit(app).await;
        }
        Ok(())
    }

    async fn exec_panic_stop_all(&self, app: &AppHandle) -> Result<(), String> {
        // R9: Set dedicated atomic panic flag immediately so full queues never swallow Panic Stop.
        self.telemetry.panic_requested.store(true, Ordering::Release);
        self.send_mixer_cmd(MixerCommand::PanicStopAll);
        self.force_release_ptt();

        let stopped = {
            let mut engine = self.engine.write().await;
            engine.active_pads.drain(..).collect::<Vec<ActivePadPlayback>>()
        };
        let retired_tails: Vec<TailStreamHandle> = {
            let mut tails = self.active_tails.lock().await;
            tails.drain(..).map(|t| t.handle).collect()
        };

        if !retired_tails.is_empty() {
            tokio::task::spawn_blocking(move || drop(retired_tails));
        }

        for active in stopped {
            self.emit_and_broadcast(
                app,
                ServerEvent::PadProgress {
                    pad_id: active.pad_id,
                    is_playing: false,
                    position_ms: 0,
                    duration_ms: active.duration_ms,
                    started_at_ms: 0,
                },
            )
            .await;
        }
        self.sync_state_and_emit(app).await;
        Ok(())
    }

    async fn exec_set_bus_gain(
        &self,
        app: &AppHandle,
        bus: BusId,
        gain_db: f32,
        muted: bool,
    ) -> Result<(), String> {
        if !gain_db.is_finite() {
            return Err("invalid non-finite bus gain_db".to_string());
        }
        let clamped_gain_db = sanitize_bus_gain_db(gain_db);
        self.send_mixer_cmd(MixerCommand::SetBusGain {
            bus,
            gain_db: clamped_gain_db,
            muted,
        });

        let bus_states_snapshot = {
            let mut engine = self.engine.write().await;
            if let Some(entry) = engine.bus_states.iter_mut().find(|b| b.bus == bus) {
                entry.gain_db = clamped_gain_db;
                entry.muted = muted;
            } else {
                engine.bus_states.push(BusGainState {
                    bus,
                    gain_db: clamped_gain_db,
                    muted,
                });
            }
            engine.bus_states.clone()
        };

        if let Ok(json) = serde_json::to_string(&bus_states_snapshot) {
            if let Ok(db) = self.db.lock() {
                let _ = db.set_setting(SETTING_BUS_STATES, &json);
            }
        }
        self.sync_state_and_emit(app).await;
        Ok(())
    }

    async fn exec_set_auto_ducking(
        &self,
        app: &AppHandle,
        enabled: bool,
        attenuation_db: Option<f32>,
    ) -> Result<(), String> {
        if let Some(att) = attenuation_db {
            if !att.is_finite() {
                return Err("invalid non-finite ducking attenuation_db".to_string());
            }
        }
        let (att_db, updated_profile) = {
            let mut engine = self.engine.write().await;
            let raw_att = attenuation_db.unwrap_or(engine.ducking_attenuation_db);
            let att = sanitize_ducking_db(raw_att);
            engine.auto_ducking_enabled = enabled;
            engine.ducking_attenuation_db = att;
            let active_id = engine.active_profile_id.clone();
            let mut updated = None;
            if let Some(prof) = engine.profiles.iter_mut().find(|p| p.id == active_id) {
                prof.auto_ducking_enabled = enabled;
                prof.ducking_attenuation_db = att;
                updated = Some(prof.clone());
            }
            (att, updated)
        };

        self.send_mixer_cmd(MixerCommand::SetAutoDucking {
            enabled,
            attenuation_db: att_db,
        });

        if let Ok(db) = self.db.lock() {
            let _ = db.set_setting(SETTING_AUTO_DUCKING_ENABLED, &enabled.to_string());
            let _ = db.set_setting(SETTING_DUCKING_ATTENUATION_DB, &att_db.to_string());
            if let Some(ref prof) = updated_profile {
                let sort_order = db
                    .list_profiles()
                    .ok()
                    .and_then(|list| list.iter().position(|p| p.id == prof.id))
                    .unwrap_or(0) as u32;
                let _ = db.upsert_profile(prof, sort_order);
            }
        }
        self.sync_state_and_emit(app).await;
        Ok(())
    }

    async fn exec_request_clip_snapshot(
        &self,
        app: &AppHandle,
        _duration_ms: Option<u64>,
    ) -> Result<ClipSnapshotDto, String> {
        let (duration_ms, peak_waveform) = {
            let mut clipper = self.clipper.lock().await;
            clipper.drain_tap();
            (clipper.buffered_duration_ms(), clipper.peak_waveform_120())
        };

        let clip_id = Self::generate_id("clip");
        let dto = ClipSnapshotDto {
            clip_id: clip_id.clone(),
            duration_ms,
            peak_waveform: peak_waveform.clone(),
            sample_rate_hz: INTERNAL_SAMPLE_RATE_HZ,
        };

        if let Some(handle) = self.server.lock().await.as_ref() {
            handle.register_clip_snapshot(ClipWaveformSnapshot {
                clip_id: clip_id.clone(),
                duration_ms,
                sample_rate_hz: INTERNAL_SAMPLE_RATE_HZ,
                peak_waveform: peak_waveform.clone(),
            });
        }

        self.emit_and_broadcast(
            app,
            ServerEvent::ClipPreviewReady {
                clip_id,
                duration_ms,
                peak_waveform,
                sample_rate_hz: INTERNAL_SAMPLE_RATE_HZ,
            },
        )
        .await;

        Ok(dto)
    }

    async fn exec_save_trimmed_clip(
        &self,
        app: &AppHandle,
        start_ms: u64,
        end_ms: u64,
        title: String,
        board_id: String,
    ) -> Result<SoundPad, String> {
        let pad_id = Self::generate_id("pad");
        let dest_path = self.clips_dir.join(format!("{pad_id}.wav"));
        std::fs::create_dir_all(&self.clips_dir)
            .map_err(|e| format!("failed to prepare clips directory: {e}"))?;

        {
            let mut clipper = self.clipper.lock().await;
            if clipper.buffered_frames() == 0 {
                clipper.drain_tap();
            }
            clipper
                .trim_to_wav(start_ms, end_ms, &dest_path)
                .map_err(|e| e.to_string())?;
        }

        let path_clone = dest_path.clone();
        let header = tokio::task::spawn_blocking(move || load_clip_header(&path_clone))
            .await
            .map_err(|e| format!("clip analysis join error: {e}"))?
            .map_err(|e| format!("clip analysis failed: {e}"))?;

        let sort_order = {
            let engine = self.engine.read().await;
            engine
                .profiles
                .iter()
                .flat_map(|p| p.boards.iter())
                .find(|b| b.id == board_id)
                .map(|b| b.pads.len() as u32)
                .unwrap_or(0)
        };

        let clean_title = if title.trim().is_empty() {
            "Live Clip".to_string()
        } else {
            title.trim().to_string()
        };

        let pad = SoundPad {
            id: pad_id.clone(),
            board_id,
            title: clean_title,
            file_path: dest_path.to_string_lossy().into_owned(),
            mode: PlayMode::OneShot,
            bus: PadBus::Sfx,
            category: PadCategory::Reaction,
            choke_group: None,
            lufs_gain_db: header.lufs_gain_db,
            measured_lufs: header.measured_lufs,
            user_gain_db: 0.0,
            duration_ms: header.duration_ms,
            loop_start_ms: None,
            loop_end_ms: None,
            peak_waveform: header.peak_waveform.clone(),
            hotkey: None,
            tags: vec!["live-clip".to_string()],
            sort_order,
        };

        {
            let db = self.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            db.upsert_pad(&pad).map_err(|e| e.to_string())?;
        }

        {
            let mut engine = self.engine.write().await;
            engine.header_cache.insert(pad.id.clone(), header.clone());
        }
        if let Some(handle) = self.server.lock().await.as_ref() {
            handle.register_pad_voice(RegisteredPadVoice {
                pad_id: pad.id.clone(),
                choke_group: pad.choke_group.clone(),
                bus: pad.bus,
                mode: pad.mode,
                gain_linear: db_to_linear(pad.lufs_gain_db + pad.user_gain_db),
                header_interleaved: Arc::clone(&header.header_interleaved),
                total_frames: header.total_frames,
                source_path: Some(header.source_path.clone()),
                loop_start_frame: None,
                loop_end_frame: None,
            });
        }

        self.refresh_profiles_from_db().await?;
        self.sync_state_and_emit(app).await;
        Ok(pad)
    }

    fn current_shortcut_settings_dto(&self) -> shortcuts::ShortcutSettingsDto {
        let settings = self
            .shortcut_settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let registration_errors = self
            .shortcut_issues
            .lock()
            .map(|i| i.clone())
            .unwrap_or_default();
        shortcuts::ShortcutSettingsDto {
            global_shortcuts_enabled: settings.global_shortcuts_enabled,
            toggle_hotkeys_shortcut: settings.toggle_hotkeys_shortcut,
            hotkey_toggle_chime_enabled: settings.hotkey_toggle_chime_enabled,
            panic_shortcut: settings.panic_shortcut,
            recording_mode: self.shortcut_recording_mode.load(Ordering::Acquire),
            os_supported: self.global_shortcuts_available.load(Ordering::Acquire),
            registration_errors,
        }
    }

    fn emit_shortcut_settings_changed(&self, app: &AppHandle) {
        let dto = self.current_shortcut_settings_dto();
        if let Err(err) = app.emit(shortcuts::EVENT_SHORTCUT_SETTINGS_CHANGED, &dto) {
            debug!(
                "failed to emit {} to webview: {err}",
                shortcuts::EVENT_SHORTCUT_SETTINGS_CHANGED
            );
        }
    }

    fn sync_tray_shortcut_state(&self) {
        let settings = self
            .shortcut_settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        if let Ok(guard) = self.tray_toggle_item.lock() {
            if let Some(ref item) = *guard {
                let _ = item.set_text(shortcuts::format_tray_toggle_label(&settings));
            }
        }
        if let Ok(guard) = self.tray_icon.lock() {
            if let Some(ref icon) = *guard {
                let _ = icon.set_tooltip(Some(shortcuts::format_tray_tooltip(&settings)));
            }
        }
    }

    async fn sync_global_shortcuts(&self, app: &AppHandle) -> Vec<shortcuts::ShortcutRegistrationIssue> {
        if let Ok(mut pressed) = self.pressed_shortcuts.lock() {
            pressed.clear();
        }
        if let Ok(mut map) = self.shortcut_map.lock() {
            map.clear();
        }

        let recording_mode = self.shortcut_recording_mode.load(Ordering::Acquire);
        let settings = self
            .shortcut_settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        let planned = {
            let engine = self.engine.read().await;
            let active_profile = engine
                .profiles
                .iter()
                .find(|p| p.id == engine.active_profile_id);
            shortcuts::plan_shortcut_registrations(&settings, recording_mode, active_profile)
        };

        let mut issues: Vec<shortcuts::ShortcutRegistrationIssue> = Vec::new();
        let available = self.global_shortcuts_available.load(Ordering::Acquire);
        let gs_opt = app.try_state::<tauri_plugin_global_shortcut::GlobalShortcut<tauri::Wry>>();

        if let Some(gs) = gs_opt.as_ref() {
            let _ = gs.unregister_all();
        }

        if !recording_mode {
            if !available || gs_opt.is_none() {
                for reg in planned {
                    let err = shortcuts::ShortcutCommandError::os_registration_failed(
                        &reg.shortcut_str,
                        "Global shortcuts are unavailable on this display server (Wayland / headless)",
                    );
                    issues.push(shortcuts::ShortcutRegistrationIssue {
                        target: reg.target,
                        label: reg.label,
                        shortcut: reg.shortcut_str,
                        kind: shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                        message: err.message,
                    });
                }
            } else if let Some(gs) = gs_opt.as_ref() {
                let mut seen_ids = HashSet::new();
                for reg in planned {
                    match reg.shortcut_str.parse::<Shortcut>() {
                        Ok(shortcut) => {
                            let id = shortcut.id();
                            if !seen_ids.insert(id) {
                                continue;
                            }
                            match gs.register(shortcut) {
                                Ok(()) => {
                                    if let Ok(mut map) = self.shortcut_map.lock() {
                                        map.insert(id, reg.action);
                                    }
                                }
                                Err(err) => {
                                    debug!(
                                        "could not register global shortcut '{}' ({}): {err}",
                                        reg.shortcut_str, reg.label
                                    );
                                    let cmd_err = shortcuts::ShortcutCommandError::os_registration_failed(
                                        &reg.shortcut_str,
                                        err.to_string(),
                                    );
                                    issues.push(shortcuts::ShortcutRegistrationIssue {
                                        target: reg.target,
                                        label: reg.label,
                                        shortcut: reg.shortcut_str,
                                        kind: shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                                        message: cmd_err.message,
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            debug!(
                                "ignoring unparseable global shortcut '{}' ({}): {err}",
                                reg.shortcut_str, reg.label
                            );
                            issues.push(shortcuts::ShortcutRegistrationIssue {
                                target: reg.target,
                                label: reg.label,
                                shortcut: reg.shortcut_str.clone(),
                                kind: shortcuts::ShortcutErrorKind::InvalidFormat,
                                message: format!("Unrecognized shortcut \"{}\": {err}", reg.shortcut_str),
                            });
                        }
                    }
                }
            }
        }

        if let Ok(mut guard) = self.shortcut_issues.lock() {
            *guard = issues.clone();
        }
        self.sync_tray_shortcut_state();
        issues
    }

    async fn exec_set_global_shortcuts_enabled(
        &self,
        app: &AppHandle,
        enabled: bool,
        play_chime: bool,
    ) -> Result<shortcuts::ShortcutSettingsDto, String> {
        let (changed, chime_enabled) = {
            let mut settings = self
                .shortcut_settings
                .lock()
                .map_err(|_| "shortcut settings lock poisoned".to_string())?;
            let changed = settings.global_shortcuts_enabled != enabled;
            settings.global_shortcuts_enabled = enabled;
            (changed, settings.hotkey_toggle_chime_enabled)
        };

        {
            let db = self.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            shortcuts::persist_global_shortcuts_enabled(&db, enabled)?;
        }

        self.sync_global_shortcuts(app).await;

        if play_chime && changed && chime_enabled {
            self.send_mixer_cmd(MixerCommand::PlayMonitorChime { ascending: enabled });
        }

        self.emit_shortcut_settings_changed(app);
        Ok(self.current_shortcut_settings_dto())
    }

    async fn exec_toggle_global_shortcuts(
        &self,
        app: &AppHandle,
    ) -> Result<shortcuts::ShortcutSettingsDto, String> {
        let next_enabled = {
            let settings = self
                .shortcut_settings
                .lock()
                .map_err(|_| "shortcut settings lock poisoned".to_string())?;
            !settings.global_shortcuts_enabled
        };
        self.exec_set_global_shortcuts_enabled(app, next_enabled, true)
            .await
    }

    async fn switch_active_profile_board(
        &self,
        app: &AppHandle,
        profile_id: String,
        board_id: String,
    ) -> Result<(), String> {
        let (auto_duck, att_db) = {
            let mut engine = self.engine.write().await;
            let profile = engine
                .profiles
                .iter()
                .find(|p| p.id == profile_id)
                .ok_or_else(|| format!("profile '{profile_id}' not found"))?;
            if !profile.boards.iter().any(|b| b.id == board_id) {
                return Err(format!(
                    "board '{board_id}' not found in profile '{profile_id}'"
                ));
            }
            let auto_duck = profile.auto_ducking_enabled;
            let att_db = profile.ducking_attenuation_db;
            engine.active_profile_id = profile_id.clone();
            engine.active_board_id = board_id.clone();
            engine.auto_ducking_enabled = auto_duck;
            engine.ducking_attenuation_db = att_db;
            (auto_duck, att_db)
        };

        self.sync_ptt_profile(&profile_id);

        self.send_mixer_cmd(MixerCommand::SetAutoDucking {
            enabled: auto_duck,
            attenuation_db: att_db,
        });

        if let Ok(db) = self.db.lock() {
            let _ = db.set_setting(SETTING_ACTIVE_PROFILE_ID, &profile_id);
            let _ = db.set_setting(SETTING_ACTIVE_BOARD_ID, &board_id);
        }

        self.prewarm_active_board_headers().await;
        self.sync_global_shortcuts(app).await;
        self.sync_state_and_emit(app).await;
        Ok(())
    }

    async fn import_audio_from_local_path(
        &self,
        app: &AppHandle,
        source_path: &Path,
        display_path: &str,
        board_id: String,
        title: Option<String>,
        mode: Option<PlayMode>,
        bus: Option<PadBus>,
        category: Option<PadCategory>,
        cleanup_source_on_error: bool,
    ) -> Result<SoundPad, String> {
        let pad_id = Self::generate_id("pad");
        let emit_progress = |stage: &'static str, progress: f32, error: Option<String>| {
            let payload = ImportProgressPayload {
                file_path: display_path.to_string(),
                pad_id: Some(pad_id.clone()),
                stage,
                progress,
                error,
            };
            let _ = app.emit(EVENT_IMPORT_PROGRESS, &payload);
        };

        emit_progress("decoding", 15.0, None);

        let raw_name = strip_upload_staging_prefix(extract_original_filename(
            display_path,
            source_path,
        ));
        let (safe_name, _ext) = match sanitize_upload_filename(raw_name) {
            Ok(pair) => pair,
            Err(err) => {
                if cleanup_source_on_error {
                    let _ = std::fs::remove_file(source_path);
                }
                emit_progress("error", 0.0, Some(err.clone()));
                return Err(err);
            }
        };

        std::fs::create_dir_all(&self.audio_dir).map_err(|e| {
            let msg = format!("failed to create audio directory: {e}");
            emit_progress("error", 0.0, Some(msg.clone()));
            msg
        })?;

        let stored_path = self.audio_dir.join(format!("{pad_id}_{safe_name}"));
        if source_path != stored_path {
            if let Err(err) = std::fs::copy(source_path, &stored_path) {
                if cleanup_source_on_error {
                    let _ = std::fs::remove_file(source_path);
                }
                let msg = format!("failed to copy audio file: {err}");
                emit_progress("error", 0.0, Some(msg.clone()));
                return Err(msg);
            }
        }

        emit_progress("normalizing", 55.0, None);

        let analyze_path = stored_path.clone();
        let header = match tokio::task::spawn_blocking(move || load_clip_header(&analyze_path)).await
        {
            Ok(Ok(hdr)) => hdr,
            Ok(Err(err)) => {
                let _ = std::fs::remove_file(&stored_path);
                let msg = format!("audio decode/LUFS analysis failed: {err}");
                emit_progress("error", 0.0, Some(msg.clone()));
                return Err(msg);
            }
            Err(err) => {
                let _ = std::fs::remove_file(&stored_path);
                let msg = format!("audio decode task failed: {err}");
                emit_progress("error", 0.0, Some(msg.clone()));
                return Err(msg);
            }
        };

        emit_progress("saving", 85.0, None);

        let default_title = derive_original_pad_title(raw_name, &safe_name);
        let resolved_title = title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or(default_title);

        let sort_order = {
            let engine = self.engine.read().await;
            engine
                .profiles
                .iter()
                .flat_map(|p| p.boards.iter())
                .find(|b| b.id == board_id)
                .map(|b| b.pads.len() as u32)
                .unwrap_or(0)
        };

        let pad = SoundPad {
            id: pad_id.clone(),
            board_id,
            title: resolved_title,
            file_path: stored_path.to_string_lossy().into_owned(),
            mode: mode.unwrap_or(PlayMode::OneShot),
            bus: bus.unwrap_or(PadBus::Sfx),
            category: category.unwrap_or(PadCategory::Stinger),
            choke_group: None,
            lufs_gain_db: header.lufs_gain_db,
            measured_lufs: header.measured_lufs,
            user_gain_db: 0.0,
            duration_ms: header.duration_ms,
            loop_start_ms: None,
            loop_end_ms: None,
            peak_waveform: header.peak_waveform.clone(),
            hotkey: None,
            tags: Vec::new(),
            sort_order,
        };

        if let Err(err) = self
            .db
            .lock()
            .map_err(|_| "DB lock poisoned".to_string())
            .and_then(|db| db.upsert_pad(&pad).map_err(|e| e.to_string()))
        {
            let _ = std::fs::remove_file(&stored_path);
            emit_progress("error", 0.0, Some(err.clone()));
            return Err(err);
        }

        {
            let mut engine = self.engine.write().await;
            engine.header_cache.insert(pad.id.clone(), header.clone());
        }
        if let Some(handle) = self.server.lock().await.as_ref() {
            handle.register_pad_voice(RegisteredPadVoice {
                pad_id: pad.id.clone(),
                choke_group: pad.choke_group.clone(),
                bus: pad.bus,
                mode: pad.mode,
                gain_linear: db_to_linear(pad.lufs_gain_db + pad.user_gain_db),
                header_interleaved: Arc::clone(&header.header_interleaved),
                total_frames: header.total_frames,
                source_path: Some(header.source_path.clone()),
                loop_start_frame: None,
                loop_end_frame: None,
            });
        }

        self.refresh_profiles_from_db().await?;
        self.sync_state_and_emit(app).await;
        emit_progress("done", 100.0, None);
        Ok(pad)
    }

    async fn import_pack_from_path(
        &self,
        app: &AppHandle,
        archive_path: &Path,
    ) -> Result<BoardProfile, String> {
        let extract_dir = self.packs_dir.join(Self::generate_id("pack"));
        let src_clone = archive_path.to_path_buf();
        let extract_clone = extract_dir.clone();

        let mut profile =
            tokio::task::spawn_blocking(move || import_pack(&src_clone, &extract_clone))
                .await
                .map_err(|e| format!("pack import join error: {e}"))?
                .map_err(|e| format!("failed to import .klipdeck pack: {e}"))?;

        let existing_count = {
            let db = self.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            db.list_profiles().map_err(|e| e.to_string())?.len() as u32
        };

        // Ensure unique IDs if importing an existing profile ID cleanly updates or keeps valid hierarchy.
        if profile.boards.is_empty() {
            profile.boards.push(Board {
                id: Self::generate_id("board"),
                profile_id: profile.id.clone(),
                name: "Main Board".to_string(),
                sort_order: 0,
                pads: Vec::new(),
            });
        }

        {
            let db = self.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            db.upsert_profile(&profile, existing_count)
                .map_err(|e| e.to_string())?;
        }

        {
            let mut engine = self.engine.write().await;
            engine.active_profile_id = profile.id.clone();
            if let Some(first_board) = profile.boards.first() {
                engine.active_board_id = first_board.id.clone();
            }
        }
        if let Ok(db) = self.db.lock() {
            let _ = db.set_setting(SETTING_ACTIVE_PROFILE_ID, &profile.id);
            if let Some(first_board) = profile.boards.first() {
                let _ = db.set_setting(SETTING_ACTIVE_BOARD_ID, &first_board.id);
            }
        }

        self.refresh_profiles_from_db().await?;
        self.prewarm_active_board_headers().await;
        self.sync_global_shortcuts(app).await;
        self.sync_state_and_emit(app).await;
        Ok(profile)
    }

    fn shutdown_blocking(&self) {
        if self.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }
        info!("Shutting down KlipDeck audio backend and embedded server");

        let _ = self.forwarder_shutdown_tx.send(true);
        self.force_release_ptt();

        if let Ok(mut backend) = self.backend.lock() {
            backend.stop_cleanly();
        }

        tauri::async_runtime::block_on(async {
            let tails: Vec<TailStreamHandle> = {
                let mut guard = self.active_tails.lock().await;
                guard.drain(..).map(|t| t.handle).collect()
            };
            drop(tails);

            if let Some(handle) = self.server.lock().await.take() {
                handle.shutdown().await;
            }
        });

        if let Ok(mut tasks) = self.background_tasks.lock() {
            for h in tasks.drain(..) {
                h.abort();
            }
        }
        self.drain_retired_resources();
    }
}

// ============================================================================
// Tauri v2 Commands
// ============================================================================

#[tauri::command]
async fn get_initial_state(state: State<'_, Arc<AppState>>) -> Result<ServerEvent, String> {
    let ducking_active = state.telemetry.ducking_active.load(Ordering::Acquire);
    let engine = state.engine.read().await;
    Ok(engine
        .to_state_sync_snapshot(ducking_active)
        .to_server_event())
}

#[tauri::command]
async fn get_audio_health(state: State<'_, Arc<AppState>>) -> Result<ServerEvent, String> {
    let base = {
        let engine = state.engine.read().await;
        engine.health.clone()
    };
    Ok(state
        .current_audio_health_snapshot(&base)
        .to_server_event())
}

#[tauri::command]
async fn get_rnnoise_enabled(state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    let engine = state.engine.read().await;
    Ok(engine.rnnoise_enabled)
}

#[tauri::command]
async fn dispatch_command(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    command: ClientCommand,
) -> Result<(), String> {
    state.handle_client_command(&app, command).await
}

#[tauri::command]
async fn trigger_pad(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
) -> Result<(), String> {
    state.exec_trigger_pad(&app, pad_id).await
}

#[tauri::command]
async fn release_pad(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
) -> Result<(), String> {
    state.exec_release_pad(&app, pad_id).await
}

#[tauri::command]
async fn stop_pad(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
) -> Result<(), String> {
    state.exec_stop_pad(&app, pad_id).await
}

#[tauri::command]
async fn panic_stop_all(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.exec_panic_stop_all(&app).await
}

#[tauri::command]
async fn set_bus_gain(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    bus: BusId,
    gain_db: f32,
    muted: bool,
) -> Result<(), String> {
    state.exec_set_bus_gain(&app, bus, gain_db, muted).await
}

#[tauri::command]
async fn set_auto_ducking(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
    attenuation_db: Option<f32>,
) -> Result<(), String> {
    state
        .exec_set_auto_ducking(&app, enabled, attenuation_db)
        .await
}

#[tauri::command]
async fn set_rnnoise_enabled(
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<(), String> {
    {
        let mut engine = state.engine.write().await;
        engine.rnnoise_enabled = enabled;
    }
    state.send_mixer_cmd(MixerCommand::SetDenoiserEnabled { enabled });
    let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
    db.set_setting(SETTING_RNNOISE_ENABLED, &enabled.to_string())
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn request_clip_snapshot(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    duration_ms: Option<u64>,
) -> Result<ClipSnapshotDto, String> {
    state.exec_request_clip_snapshot(&app, duration_ms).await
}

#[tauri::command]
async fn save_trimmed_clip(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    start_ms: u64,
    end_ms: u64,
    title: String,
    board_id: String,
) -> Result<SoundPad, String> {
    state
        .exec_save_trimmed_clip(&app, start_ms, end_ms, title, board_id)
        .await
}

#[tauri::command]
async fn list_profiles(state: State<'_, Arc<AppState>>) -> Result<Vec<BoardProfile>, String> {
    let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
    db.list_profiles().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    profile: BoardProfile,
) -> Result<BoardProfile, String> {
    {
        let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
        let existing = db.list_profiles().map_err(|e| e.to_string())?;
        let sort_order = existing
            .iter()
            .position(|p| p.id == profile.id)
            .unwrap_or(existing.len()) as u32;
        db.upsert_profile(&profile, sort_order)
            .map_err(|e| e.to_string())?;
    }

    state.refresh_profiles_from_db().await?;
    state.prewarm_active_board_headers().await;
    state.sync_global_shortcuts(&app).await;
    state.sync_state_and_emit(&app).await;
    Ok(profile)
}

#[tauri::command]
async fn delete_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    profile_id: String,
) -> Result<(), String> {
    {
        let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
        db.delete_profile(&profile_id).map_err(|e| e.to_string())?;
    }

    let profiles = state.refresh_profiles_from_db().await?;
    if profiles.is_empty() {
        let fallback = BoardProfile {
            id: "profile-default".to_string(),
            name: "Default".to_string(),
            description: "Default KlipDeck studio profile".to_string(),
            auto_ducking_enabled: true,
            ducking_attenuation_db: DEFAULT_DUCKING_DB,
            ptt_enabled: false,
            ptt_key: None,
            window_match_pattern: None,
            boards: vec![Board {
                id: "board-main".to_string(),
                profile_id: "profile-default".to_string(),
                name: "Main Board".to_string(),
                sort_order: 0,
                pads: Vec::new(),
            }],
        };
        {
            let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
            db.upsert_profile(&fallback, 0).map_err(|e| e.to_string())?;
        }
        state.refresh_profiles_from_db().await?;
    }

    state.prewarm_active_board_headers().await;
    state.sync_global_shortcuts(&app).await;
    state.sync_state_and_emit(&app).await;
    Ok(())
}

#[tauri::command]
async fn save_board(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    board: Board,
) -> Result<Board, String> {
    {
        let db = self_db_lock(&state)?;
        let existing_pads = db
            .list_pads_for_board(&board.id)
            .map_err(|e| e.to_string())?;
        for old_pad in existing_pads {
            if !board.pads.iter().any(|p| p.id == old_pad.id) {
                db.raw_connection()
                    .execute("DELETE FROM pads WHERE id = ?1", rusqlite_params(&old_pad.id))
                    .map_err(|e| e.to_string())?;
            }
        }
        db.upsert_board(&board).map_err(|e| e.to_string())?;
    }

    state.refresh_profiles_from_db().await?;
    state.prewarm_active_board_headers().await;
    state.sync_global_shortcuts(&app).await;
    state.sync_state_and_emit(&app).await;
    Ok(board)
}

fn self_db_lock<'a>(
    state: &'a State<'_, Arc<AppState>>,
) -> Result<std::sync::MutexGuard<'a, Database>, String> {
    state.db.lock().map_err(|_| "DB lock poisoned".to_string())
}

fn rusqlite_params(id: &str) -> [&str; 1] {
    [id]
}

fn extract_original_filename<'a>(display_path: &'a str, source_path: &'a Path) -> &'a str {
    display_path
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| source_path.file_name().and_then(|n| n.to_str()))
        .unwrap_or("audio.wav")
}

fn strip_upload_staging_prefix(name: &str) -> &str {
    for prefix in ["upload-", "upload_"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if let Some((hex, tail)) = rest.split_once(['-', '_']) {
                if !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    if let Some((digits, original)) = tail.split_once('_') {
                        if !digits.is_empty()
                            && digits.chars().all(|c| c.is_ascii_digit())
                            && !original.is_empty()
                        {
                            return original;
                        }
                    }
                }
            }
        }
    }
    name
}

fn derive_original_pad_title(raw_name: &str, safe_name: &str) -> String {
    let raw_stem = Path::new(raw_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let fallback_stem = Path::new(safe_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    raw_stem
        .or(fallback_stem)
        .unwrap_or("Imported Pad")
        .to_string()
}

fn repair_legacy_upload_title(title: &str, file_path: &str) -> Option<String> {
    let (_, after_upload_marker) = file_path.split_once("_upload-")?;
    let (hex, tail) = after_upload_marker.split_once('-')?;
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let (digits, _) = tail.split_once('_')?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    let expected_prefix = format!("upload {hex} {digits} ");
    let stripped = title.strip_prefix(&expected_prefix)?.trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

#[tauri::command]
async fn set_active_board(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    profile_id: String,
    board_id: String,
) -> Result<(), String> {
    state
        .switch_active_profile_board(&app, profile_id, board_id)
        .await
}

#[tauri::command]
async fn rename_pad(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
    title: String,
) -> Result<SoundPad, String> {
    let trimmed = title.trim().to_string();
    if trimmed.is_empty() {
        return Err("Clip name cannot be empty.".to_string());
    }
    if trimmed.chars().count() > 120 {
        return Err("Clip name must be 120 characters or fewer.".to_string());
    }

    let existing_pad = {
        let engine = state.engine.read().await;
        engine
            .profiles
            .iter()
            .flat_map(|p| p.boards.iter())
            .flat_map(|b| b.pads.iter())
            .find(|p| p.id == pad_id)
            .cloned()
    };

    let mut pad = if let Some(pad) = existing_pad {
        pad
    } else {
        let db = self_db_lock(&state)?;
        let profiles = db.list_profiles().map_err(|e| e.to_string())?;
        profiles
            .into_iter()
            .flat_map(|p| p.boards.into_iter())
            .flat_map(|b| b.pads.into_iter())
            .find(|p| p.id == pad_id)
            .ok_or_else(|| format!("Clip '{pad_id}' not found."))?
    };

    pad.title = trimmed;

    {
        let db = self_db_lock(&state)?;
        db.upsert_pad(&pad).map_err(|e| e.to_string())?;
    }

    state.refresh_profiles_from_db().await?;
    state.sync_state_and_emit(&app).await;
    Ok(pad)
}

#[tauri::command]
async fn get_shortcut_settings(
    state: State<'_, Arc<AppState>>,
) -> Result<shortcuts::ShortcutSettingsDto, shortcuts::ShortcutCommandError> {
    Ok(state.current_shortcut_settings_dto())
}

#[tauri::command]
async fn set_global_shortcuts_enabled(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<shortcuts::ShortcutSettingsDto, shortcuts::ShortcutCommandError> {
    state
        .exec_set_global_shortcuts_enabled(&app, enabled, true)
        .await
        .map_err(|msg| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                msg,
            )
        })
}

#[tauri::command]
async fn set_toggle_hotkeys_shortcut(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    hotkey: Option<String>,
) -> Result<shortcuts::ShortcutSettingsDto, shortcuts::ShortcutCommandError> {
    let prev_settings = state
        .shortcut_settings
        .lock()
        .map_err(|_| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                "shortcut settings lock poisoned",
            )
        })?
        .clone();
    let profiles = {
        let engine = state.engine.read().await;
        engine.profiles.clone()
    };

    let validated = shortcuts::validate_toggle_hotkeys_shortcut(
        hotkey.as_deref(),
        &prev_settings,
        &profiles,
    )?;

    {
        let mut guard = state.shortcut_settings.lock().map_err(|_| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                "shortcut settings lock poisoned",
            )
        })?;
        guard.toggle_hotkeys_shortcut = validated.clone();
    }
    {
        let db = self_db_lock(&state).map_err(|e| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                e,
            )
        })?;
        shortcuts::persist_toggle_hotkeys_shortcut(&db, &validated).map_err(|e| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                e,
            )
        })?;
    }

    let recording_mode = state.shortcut_recording_mode.load(Ordering::Acquire);
    let issues = state.sync_global_shortcuts(&app).await;
    if let Some(ref target_sc) = validated {
        if !recording_mode {
            if let Some(issue) = issues.into_iter().find(|i| i.target == "toggle_hotkeys") {
                // Roll back so the UI never reflects a toggle hotkey rejected by the OS.
                if let Ok(mut guard) = state.shortcut_settings.lock() {
                    guard.toggle_hotkeys_shortcut = prev_settings.toggle_hotkeys_shortcut.clone();
                }
                if let Ok(db) = state.db.lock() {
                    let _ = shortcuts::persist_toggle_hotkeys_shortcut(
                        &db,
                        &prev_settings.toggle_hotkeys_shortcut,
                    );
                }
                state.sync_global_shortcuts(&app).await;
                state.emit_shortcut_settings_changed(&app);
                return Err(shortcuts::ShortcutCommandError::os_registration_failed(
                    target_sc,
                    issue.message,
                ));
            }
        }
    }

    state.emit_shortcut_settings_changed(&app);
    Ok(state.current_shortcut_settings_dto())
}

#[tauri::command]
async fn set_hotkey_toggle_chime_enabled(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<shortcuts::ShortcutSettingsDto, shortcuts::ShortcutCommandError> {
    {
        let mut guard = state.shortcut_settings.lock().map_err(|_| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                "shortcut settings lock poisoned",
            )
        })?;
        guard.hotkey_toggle_chime_enabled = enabled;
    }
    {
        let db = self_db_lock(&state).map_err(|e| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                e,
            )
        })?;
        shortcuts::persist_hotkey_toggle_chime_enabled(&db, enabled).map_err(|e| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                e,
            )
        })?;
    }
    state.emit_shortcut_settings_changed(&app);
    Ok(state.current_shortcut_settings_dto())
}

#[tauri::command]
async fn set_shortcut_recording_mode(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    recording: bool,
) -> Result<shortcuts::ShortcutSettingsDto, shortcuts::ShortcutCommandError> {
    state
        .shortcut_recording_mode
        .store(recording, Ordering::Release);
    state.sync_global_shortcuts(&app).await;
    state.emit_shortcut_settings_changed(&app);
    Ok(state.current_shortcut_settings_dto())
}

#[tauri::command]
async fn set_pad_hotkey(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
    hotkey: Option<String>,
    force_reassign: bool,
) -> Result<SoundPad, shortcuts::ShortcutCommandError> {
    let settings = state
        .shortcut_settings
        .lock()
        .map_err(|_| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                "shortcut settings lock poisoned",
            )
        })?
        .clone();

    let profiles = {
        let engine = state.engine.read().await;
        engine.profiles.clone()
    };

    let plan = shortcuts::validate_pad_hotkey(
        &pad_id,
        hotkey.as_deref(),
        force_reassign,
        &settings,
        &profiles,
    )?;

    let mut rollback_pads: Vec<(String, Option<String>)> = Vec::new();
    let updated_pad = {
        let db = self_db_lock(&state).map_err(|e| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                e,
            )
        })?;

        for conflict_id in &plan.cleared_conflict_pad_ids {
            if let Some(mut conflict_pad) = db.get_pad(conflict_id).map_err(|e| {
                shortcuts::ShortcutCommandError::new(
                    shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                    e.to_string(),
                )
            })? {
                rollback_pads.push((conflict_pad.id.clone(), conflict_pad.hotkey.clone()));
                conflict_pad.hotkey = None;
                db.upsert_pad(&conflict_pad).map_err(|e| {
                    shortcuts::ShortcutCommandError::new(
                        shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                        e.to_string(),
                    )
                })?;
            }
        }

        let mut target_pad = db
            .get_pad(&pad_id)
            .map_err(|e| {
                shortcuts::ShortcutCommandError::new(
                    shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                    e.to_string(),
                )
            })?
            .ok_or_else(|| {
                shortcuts::ShortcutCommandError::not_found(format!("Clip '{pad_id}' not found."))
            })?;
        rollback_pads.push((target_pad.id.clone(), target_pad.hotkey.clone()));
        target_pad.hotkey = plan.normalized_hotkey.clone();
        db.upsert_pad(&target_pad).map_err(|e| {
            shortcuts::ShortcutCommandError::new(
                shortcuts::ShortcutErrorKind::OsRegistrationFailed,
                e.to_string(),
            )
        })?;
        target_pad
    };

    state.refresh_profiles_from_db().await.map_err(|e| {
        shortcuts::ShortcutCommandError::new(shortcuts::ShortcutErrorKind::OsRegistrationFailed, e)
    })?;

    let recording_mode = state.shortcut_recording_mode.load(Ordering::Acquire);
    let issues = state.sync_global_shortcuts(&app).await;
    let target_key = format!("pad:{pad_id}");
    if let Some(ref bound_sc) = plan.normalized_hotkey {
        if settings.global_shortcuts_enabled && !recording_mode {
            if let Some(issue) = issues.into_iter().find(|i| i.target == target_key) {
                if let Ok(db) = state.db.lock() {
                    for (prev_id, prev_hk) in rollback_pads {
                        if let Ok(Some(mut prev_pad)) = db.get_pad(&prev_id) {
                            prev_pad.hotkey = prev_hk;
                            let _ = db.upsert_pad(&prev_pad);
                        }
                    }
                }
                let _ = state.refresh_profiles_from_db().await;
                state.sync_global_shortcuts(&app).await;
                state.sync_state_and_emit(&app).await;
                state.emit_shortcut_settings_changed(&app);
                return Err(shortcuts::ShortcutCommandError::os_registration_failed(
                    bound_sc,
                    issue.message,
                ));
            }
        }
    }

    state.sync_state_and_emit(&app).await;
    state.emit_shortcut_settings_changed(&app);
    Ok(updated_pad)
}

#[tauri::command]
async fn update_pad_metadata(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
    name: String,
    play_mode: PlayMode,
    gain_db: f32,
) -> Result<SoundPad, String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err("Clip name cannot be empty.".to_string());
    }
    if trimmed.chars().count() > 120 {
        return Err("Clip name must be 120 characters or fewer.".to_string());
    }
    if !gain_db.is_finite() {
        return Err("Gain offset must be a finite number.".to_string());
    }
    let clamped_gain_db = gain_db.clamp(-24.0, 12.0);

    let mut pad = {
        let db = self_db_lock(&state)?;
        db.get_pad(&pad_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Clip '{pad_id}' not found."))?
    };

    pad.title = trimmed;
    pad.mode = play_mode;
    pad.user_gain_db = clamped_gain_db;

    {
        let db = self_db_lock(&state)?;
        db.upsert_pad(&pad).map_err(|e| e.to_string())?;
    }

    let cached_hdr = {
        let engine = state.engine.read().await;
        engine.header_cache.get(&pad.id).cloned()
    };
    if let Some(hdr) = cached_hdr {
        if let Some(handle) = state.server.lock().await.as_ref() {
            handle.register_pad_voice(RegisteredPadVoice {
                pad_id: pad.id.clone(),
                choke_group: pad.choke_group.clone(),
                bus: pad.bus,
                mode: pad.mode,
                gain_linear: db_to_linear(pad.lufs_gain_db + pad.user_gain_db),
                header_interleaved: Arc::clone(&hdr.header_interleaved),
                total_frames: hdr.total_frames,
                source_path: Some(hdr.source_path.clone()),
                loop_start_frame: pad
                    .loop_start_ms
                    .map(|ms| ((ms as usize) * INTERNAL_SAMPLE_RATE_HZ as usize) / 1000),
                loop_end_frame: pad
                    .loop_end_ms
                    .map(|ms| ((ms as usize) * INTERNAL_SAMPLE_RATE_HZ as usize) / 1000),
            });
        }
    }

    state.refresh_profiles_from_db().await?;
    state.sync_state_and_emit(&app).await;
    Ok(pad)
}

#[tauri::command]
async fn delete_pad(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pad_id: String,
) -> Result<(), String> {
    let existing = {
        let db = self_db_lock(&state)?;
        db.get_pad(&pad_id).map_err(|e| e.to_string())?
    };
    let Some(pad) = existing else {
        return Err(format!("Clip '{pad_id}' not found."));
    };

    let _ = state.exec_stop_pad(&app, pad_id.clone()).await;

    let still_referenced = {
        let db = self_db_lock(&state)?;
        let removed = db.delete_pad(&pad_id).map_err(|e| e.to_string())?;
        if !removed {
            return Err(format!("Clip '{pad_id}' not found."));
        }
        db.list_profiles()
            .map_err(|e| e.to_string())?
            .into_iter()
            .flat_map(|p| p.boards)
            .flat_map(|b| b.pads)
            .any(|other| other.file_path == pad.file_path)
    };

    if !still_referenced {
        let audio_path = PathBuf::from(&pad.file_path);
        if audio_path.is_file()
            && (audio_path.starts_with(&state.audio_dir) || audio_path.starts_with(&state.clips_dir))
        {
            let _ = std::fs::remove_file(&audio_path);
        }
    }

    {
        let mut engine = state.engine.write().await;
        engine.header_cache.remove(&pad_id);
        engine.active_pads.retain(|p| p.pad_id != pad_id);
    }

    state.refresh_profiles_from_db().await?;
    state.sync_global_shortcuts(&app).await;
    state.sync_state_and_emit(&app).await;
    state.emit_shortcut_settings_changed(&app);
    Ok(())
}

#[tauri::command]
async fn import_audio_file(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    file_path: String,
    board_id: String,
    title: Option<String>,
    mode: Option<PlayMode>,
    bus: Option<PadBus>,
    category: Option<PadCategory>,
) -> Result<SoundPad, String> {
    let src = PathBuf::from(&file_path);
    if !src.is_file() {
        let err = format!("audio file does not exist: {file_path}");
        let _ = app.emit(
            EVENT_IMPORT_PROGRESS,
            &ImportProgressPayload {
                file_path: file_path.clone(),
                pad_id: None,
                stage: "error",
                progress: 0.0,
                error: Some(err.clone()),
            },
        );
        return Err(err);
    }
    state
        .import_audio_from_local_path(&app, &src, &file_path, board_id, title, mode, bus, category, false)
        .await
}

#[tauri::command]
async fn import_audio_bytes(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    filename: String,
    bytes: Vec<u8>,
    board_id: String,
    title: Option<String>,
    mode: Option<PlayMode>,
    bus: Option<PadBus>,
    category: Option<PadCategory>,
) -> Result<SoundPad, String> {
    if bytes.is_empty() {
        return Err("uploaded audio bytes are empty".to_string());
    }
    let (safe_name, _ext) = sanitize_upload_filename(&filename)?;
    let tmp_dir = state.app_data_dir.join("tmp");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("failed to create tmp dir: {e}"))?;
    let tmp_path = tmp_dir.join(format!("{}_{safe_name}", AppState::generate_id("upload")));
    std::fs::write(&tmp_path, &bytes).map_err(|e| format!("failed to stage upload bytes: {e}"))?;

    let result = state
        .import_audio_from_local_path(
            &app,
            &tmp_path,
            &filename,
            board_id,
            title,
            mode,
            bus,
            category,
            true,
        )
        .await;
    let _ = std::fs::remove_file(&tmp_path);
    result
}

#[tauri::command]
async fn export_klipdeck_pack(
    state: State<'_, Arc<AppState>>,
    profile_id: String,
    dest_path: Option<String>,
) -> Result<String, String> {
    let profile = {
        let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
        db.get_profile(&profile_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("profile '{profile_id}' not found"))?
    };

    let dest_zip = match dest_path.filter(|p| !p.trim().is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            std::fs::create_dir_all(&state.exports_dir)
                .map_err(|e| format!("failed to prepare exports dir: {e}"))?;
            let safe_name: String = profile
                .name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let slug = if safe_name.is_empty() {
                "profile"
            } else {
                safe_name.as_str()
            };
            state
                .exports_dir
                .join(format!("{slug}_{}.klipdeck", AppState::now_epoch_ms()))
        }
    };

    let audio_base = state.audio_dir.clone();
    let dest_clone = dest_zip.clone();
    let summary = tokio::task::spawn_blocking(move || {
        export_pack(&profile, Some(&audio_base), &dest_clone)
    })
    .await
    .map_err(|e| format!("pack export join error: {e}"))?
    .map_err(|e| format!("failed to export .klipdeck pack: {e}"))?;

    Ok(summary.archive_path.to_string_lossy().into_owned())
}

#[tauri::command]
async fn import_klipdeck_pack(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    archive_path: String,
) -> Result<BoardProfile, String> {
    let path = PathBuf::from(&archive_path);
    if !path.is_file() {
        return Err(format!("pack archive does not exist: {archive_path}"));
    }
    state.import_pack_from_path(&app, &path).await
}

#[tauri::command]
async fn import_klipdeck_pack_bytes(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    filename: String,
    bytes: Vec<u8>,
) -> Result<BoardProfile, String> {
    if bytes.is_empty() {
        return Err("pack archive bytes are empty".to_string());
    }
    let tmp_dir = state.app_data_dir.join("tmp");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("failed to create tmp dir: {e}"))?;
    let safe_file: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let tmp_path = tmp_dir.join(format!(
        "{}_{}",
        AppState::generate_id("pack_upload"),
        if safe_file.is_empty() {
            "import.klipdeck"
        } else {
            safe_file.as_str()
        }
    ));
    std::fs::write(&tmp_path, &bytes).map_err(|e| format!("failed to write pack bytes: {e}"))?;
    let res = state.import_pack_from_path(&app, &tmp_path).await;
    let _ = std::fs::remove_file(&tmp_path);
    res
}

#[tauri::command]
async fn get_pairing_info(
    state: State<'_, Arc<AppState>>,
    rotate: Option<bool>,
) -> Result<PairingInfoDto, String> {
    let (port, token_opt, token_consumed, paired_devices, active_clients) = {
        let guard = state.server.lock().await;
        let handle = guard
            .as_ref()
            .ok_or_else(|| "embedded pairing server is not running".to_string())?;
        let tok = if rotate.unwrap_or(false) {
            handle.rotate_pairing_token()
        } else {
            handle.current_pairing_token()
        };
        let consumed = tok.is_none();
        (
            handle.port(),
            tok,
            consumed,
            handle.list_paired_devices(),
            handle.active_clients(),
        )
    };

    let active_tok = token_opt.unwrap_or_default();
    let bundle = build_pairing_qr_bundle(port, &active_tok).map_err(|e| e.to_string())?;
    let adb = check_adb_devices(port).await;

    Ok(PairingInfoDto {
        port,
        token: if token_consumed { String::new() } else { bundle.token },
        lan_url: if token_consumed { None } else { bundle.lan_url },
        lan_qr_svg: if token_consumed { None } else { bundle.lan_qr_svg },
        usb_url: if token_consumed {
            format!("http://127.0.0.1:{port}/")
        } else {
            bundle.usb_url
        },
        usb_qr_svg: if token_consumed {
            String::new()
        } else {
            bundle.usb_qr_svg
        },
        vpn_detected: bundle.network.vpn_detected,
        vpn_interfaces: bundle.network.vpn_interfaces,
        vpn_warning: bundle.network.vpn_warning,
        active_clients,
        adb_status: adb.status,
        adb_message: adb.message,
        token_consumed,
        paired_devices,
    })
}

#[tauri::command]
async fn rotate_pairing_token(state: State<'_, Arc<AppState>>) -> Result<PairingInfoDto, String> {
    get_pairing_info(state, Some(true)).await
}

#[tauri::command]
async fn list_paired_devices(state: State<'_, Arc<AppState>>) -> Result<Vec<PairedDeviceInfo>, String> {
    let guard = state.server.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| "embedded pairing server is not running".to_string())?;
    Ok(handle.list_paired_devices())
}

#[tauri::command]
async fn revoke_paired_device(
    state: State<'_, Arc<AppState>>,
    device_id: String,
) -> Result<Vec<PairedDeviceInfo>, String> {
    let guard = state.server.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| "embedded pairing server is not running".to_string())?;
    let _ = handle.revoke_paired_device(&device_id);
    Ok(handle.list_paired_devices())
}

#[tauri::command]
async fn enable_usb_bridge(state: State<'_, Arc<AppState>>) -> Result<AdbBridgeReport, String> {
    let port = {
        let guard = state.server.lock().await;
        guard
            .as_ref()
            .map(|h| h.port())
            .unwrap_or(DEFAULT_SERVER_PORT)
    };
    Ok(setup_adb_reverse(port).await)
}

#[tauri::command]
async fn run_audio_health_check(
    state: State<'_, Arc<AppState>>,
    play_tone: Option<bool>,
) -> Result<health::AudioHealthReport, String> {
    let backend_error = {
        let engine = state.engine.read().await;
        engine.health.error_message.clone()
    };
    let inputs = {
        let backend = state
            .backend
            .lock()
            .map_err(|_| "audio backend lock poisoned".to_string())?;
        backend.probe_health_inputs(None, backend_error)
    };
    let report = health::run_health_check(
        inputs,
        Some(&state.mixer_cmd_tx),
        Some(state.telemetry.as_ref()),
        play_tone.unwrap_or(true),
    )
    .await;

    {
        let mut engine = state.engine.write().await;
        engine.health.watchdog_state = report.watchdog_state;
        engine.health.silent_zero_mic_detected = report.silent_zero_mic_detected;
        engine.health.sample_rate_hz = report.sample_rate_hz;
        engine.health.virtual_mic_name = report.virtual_mic_name.clone();
    }

    Ok(report)
}

#[tauri::command]
async fn get_ptt_config(state: State<'_, Arc<AppState>>) -> Result<ptt::PttConfig, String> {
    let engine = state
        .ptt_engine
        .lock()
        .map_err(|_| "PTT engine lock poisoned".to_string())?;
    Ok(engine.config().clone())
}

#[tauri::command]
async fn set_ptt_config(
    state: State<'_, Arc<AppState>>,
    mut config: ptt::PttConfig,
) -> Result<ptt::PttConfig, String> {
    if config.anti_cheat_advisory.trim().is_empty() {
        config.anti_cheat_advisory = ptt::ANTI_CHEAT_ADVISORY.to_string();
    }
    let json = serde_json::to_string(&config).map_err(|e| e.to_string())?;
    {
        let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
        db.set_setting(SETTING_PTT_CONFIG, &json)
            .map_err(|e| e.to_string())?;
    }
    let saved = {
        let mut engine = state
            .ptt_engine
            .lock()
            .map_err(|_| "PTT engine lock poisoned".to_string())?;
        engine.set_config(config, Instant::now());
        engine.config().clone()
    };
    Ok(saved)
}

#[tauri::command]
async fn get_auto_profile_rules(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<ptt::AutoProfileRule>, String> {
    let matcher = state
        .auto_profile_matcher
        .lock()
        .map_err(|_| "auto-profile matcher lock poisoned".to_string())?;
    Ok(matcher.rules().to_vec())
}

#[tauri::command]
async fn set_auto_profile_rules(
    state: State<'_, Arc<AppState>>,
    rules: Vec<ptt::AutoProfileRule>,
) -> Result<Vec<ptt::AutoProfileRule>, String> {
    let json = serde_json::to_string(&rules).map_err(|e| e.to_string())?;
    {
        let db = state.db.lock().map_err(|_| "DB lock poisoned".to_string())?;
        db.set_setting(SETTING_AUTO_PROFILE_RULES, &json)
            .map_err(|e| e.to_string())?;
    }
    let saved = {
        let mut matcher = state
            .auto_profile_matcher
            .lock()
            .map_err(|_| "auto-profile matcher lock poisoned".to_string())?;
        matcher.set_rules(rules);
        matcher.rules().to_vec()
    };
    Ok(saved)
}

// ============================================================================
// Setup, Tray, Background Loops & Entrypoint
// ============================================================================

fn default_bus_states() -> Vec<BusGainState> {
    vec![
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
    ]
}

fn setup_tray(
    app: &AppHandle,
    state: &Arc<AppState>,
    initial_settings: &shortcuts::ShortcutSettings,
) -> Result<(), tauri::Error> {
    let show_item = MenuItem::with_id(app, "show", "Show KlipDeck", true, None::<&str>)?;
    let toggle_label = shortcuts::format_tray_toggle_label(initial_settings);
    let toggle_hotkeys_item =
        MenuItem::with_id(app, "toggle_hotkeys", &toggle_label, true, None::<&str>)?;
    let panic_item = MenuItem::with_id(app, "panic", "Panic Stop All", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit KlipDeck", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&show_item, &toggle_hotkeys_item, &panic_item, &quit_item],
    )?;

    let mut builder = TrayIconBuilder::with_id("klipdeck-tray")
        .menu(&menu)
        .tooltip(shortcuts::format_tray_tooltip(initial_settings))
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
            "toggle_hotkeys" => {
                let state = Arc::clone(&*app.state::<Arc<AppState>>());
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = state.exec_toggle_global_shortcuts(&app_handle).await;
                });
            }
            "panic" => {
                let state = Arc::clone(&*app.state::<Arc<AppState>>());
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = state.exec_panic_stop_all(&app_handle).await;
                });
            }
            "quit" => {
                app.state::<Arc<AppState>>().shutdown_blocking();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let tray_icon = builder.build(app)?;
    if let Ok(mut guard) = state.tray_toggle_item.lock() {
        *guard = Some(toggle_hotkeys_item);
    }
    if let Ok(mut guard) = state.tray_icon.lock() {
        *guard = Some(tray_icon);
    }
    Ok(())
}

fn spawn_background_orchestration(
    app: AppHandle,
    state: Arc<AppState>,
    mut cmd_rx_opt: Option<mpsc::Receiver<ClientCommand>>,
    mut forwarder_handle: Option<tauri::async_runtime::JoinHandle<()>>,
) {
    // R5: Dedicated non-audio OS reclaim thread draining `retired_rx` cleanly off audio & Tokio.
    let reclaim_state = Arc::clone(&state);
    let _ = std::thread::Builder::new()
        .name("klipdeck-retired-reclaim".to_string())
        .spawn(move || {
            while !reclaim_state.cleaned_up.load(Ordering::Acquire) {
                reclaim_state.drain_retired_resources();
                std::thread::sleep(Duration::from_millis(15));
            }
            reclaim_state.drain_retired_resources();
        });

    let state_clone = Arc::clone(&state);
    let app_clone = app.clone();

    let orchestrator = tauri::async_runtime::spawn(async move {
        // Prewarm 64 KB headers and register global shortcuts once the event loop is pumping.
        state_clone.prewarm_active_board_headers().await;
        state_clone.sync_global_shortcuts(&app_clone).await;
        state_clone.sync_state_and_emit(&app_clone).await;

        // Task A: Consume mobile WebSocket ClientCommands from ServerHandle::take_command_receiver().
        if let Some(mut cmd_rx) = cmd_rx_opt.take() {
            let cmd_state = Arc::clone(&state_clone);
            let cmd_app = app_clone.clone();
            let cmd_task = tauri::async_runtime::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    if let Err(err) = cmd_state.handle_client_command(&cmd_app, cmd).await {
                        warn!("mobile WS ClientCommand failed: {err}");
                    }
                }
            });
            if let Ok(mut guard) = state_clone.background_tasks.lock() {
                guard.push(cmd_task);
            }
        }

        if let Some(fh) = forwarder_handle.take() {
            if let Ok(mut guard) = state_clone.background_tasks.lock() {
                guard.push(fh);
            }
        }

        // Task B: 20 Hz VuLevels stream + off-audio-thread resource cleanup + natural pad completion.
        let vu_state = Arc::clone(&state_clone);
        let vu_app = app_clone.clone();
        let vu_task = tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(50));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_health: Option<AudioHealthSnapshot> = None;

            loop {
                ticker.tick().await;
                if vu_state.cleaned_up.load(Ordering::Acquire) {
                    break;
                }

                // 1. Reclaim retired audio-thread headers/consumers safely off the audio thread.
                vu_state.drain_retired_resources();

                // 2. Reclaim completed disk tail threads and naturally finished non-looping pads.
                let mut completed_pads: Vec<(String, u64)> = Vec::new();
                let mut finished_tails: Vec<TailStreamHandle> = Vec::new();
                {
                    let mut tails = vu_state.active_tails.lock().await;
                    let mut kept_tails = Vec::with_capacity(tails.len());
                    for entry in tails.drain(..) {
                        if entry.handle.finished.load(Ordering::Acquire) {
                            finished_tails.push(entry.handle);
                        } else {
                            kept_tails.push(entry);
                        }
                    }
                    *tails = kept_tails;
                }
                let active_sfx_count = {
                    let mut engine = vu_state.engine.write().await;
                    let mut kept_pads = Vec::with_capacity(engine.active_pads.len());
                    for active in engine.active_pads.drain(..) {
                        let elapsed = active.started_instant.elapsed().as_millis() as u64;
                        let done = active.mode != PlayMode::Loop
                            && active.duration_ms > 0
                            && elapsed >= active.duration_ms.saturating_add(40);
                        if done {
                            completed_pads.push((active.pad_id, active.duration_ms));
                        } else {
                            kept_pads.push(active);
                        }
                    }
                    engine.active_pads = kept_pads;
                    engine.active_sfx_voice_count()
                };

                if !finished_tails.is_empty() {
                    tokio::task::spawn_blocking(move || drop(finished_tails));
                }

                if !completed_pads.is_empty() {
                    vu_state.sync_ptt_sfx_voices(active_sfx_count);
                    for (pad_id, duration_ms) in completed_pads {
                        vu_state
                            .emit_and_broadcast(
                                &vu_app,
                                ServerEvent::PadProgress {
                                    pad_id,
                                    is_playing: false,
                                    position_ms: duration_ms,
                                    duration_ms,
                                    started_at_ms: 0,
                                },
                            )
                            .await;
                    }
                    vu_state.sync_state_and_emit(&vu_app).await;
                }

                if let Ok(mut ptt) = vu_state.ptt_engine.lock() {
                    let _ = ptt.poll_release(Instant::now());
                }

                // 3. Poll watchdog / silent-zero status changes and emit AudioHealthStatus immediately.
                let base_health = {
                    let engine = vu_state.engine.read().await;
                    engine.health.clone()
                };
                let cur_health = vu_state.current_audio_health_snapshot(&base_health);
                if last_health.as_ref() != Some(&cur_health) {
                    last_health = Some(cur_health.clone());
                    let health_evt = cur_health.to_server_event();
                    if let Some(handle) = vu_state.server.lock().await.as_ref() {
                        handle.update_health(cur_health);
                    }
                    let _ = vu_app.emit(EVENT_KLIPDECK, &health_evt);
                }

                // 4. Emit 20 Hz ServerEvent::VuLevels to Desktop webview.
                let vu_event = {
                    let guard = vu_state.server.lock().await;
                    guard.as_ref().map(|h| h.state().snapshot_vu_levels())
                };
                if let Some(evt) = vu_event {
                    let _ = vu_app.emit(EVENT_KLIPDECK, &evt);
                }
            }
        });

        if let Ok(mut guard) = state_clone.background_tasks.lock() {
            guard.push(vu_task);
        }

        // Task C: 1 Hz foreground-window Auto-Profile matcher.
        let ap_state = Arc::clone(&state_clone);
        let ap_app = app_clone.clone();
        let ap_task = tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(ptt::AUTO_PROFILE_POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                ticker.tick().await;
                if ap_state.cleaned_up.load(Ordering::Acquire) {
                    break;
                }

                let title = tokio::task::spawn_blocking(ptt::poll_active_window_title)
                    .await
                    .ok()
                    .flatten();

                let switch_event = {
                    ap_state
                        .auto_profile_matcher
                        .lock()
                        .ok()
                        .and_then(|mut matcher| matcher.evaluate_window_title(title.as_deref()))
                };

                let Some(ev) = switch_event else {
                    continue;
                };

                if let Err(err) = ptt::emit_auto_profile_switch(&ap_app, &ev) {
                    debug!("{err}");
                }

                let target_board = {
                    let engine = ap_state.engine.read().await;
                    if engine.active_profile_id == ev.target_profile_id {
                        None
                    } else {
                        engine
                            .profiles
                            .iter()
                            .find(|p| p.id == ev.target_profile_id)
                            .and_then(|p| p.boards.first())
                            .map(|b| b.id.clone())
                    }
                };

                if let Some(board_id) = target_board {
                    if let Err(err) = ap_state
                        .switch_active_profile_board(&ap_app, ev.target_profile_id, board_id)
                        .await
                    {
                        debug!("auto-profile switch failed: {err}");
                    }
                }
            }
        });

        if let Ok(mut guard) = state_clone.background_tasks.lock() {
            guard.push(ap_task);
        }
    });

    if let Ok(mut guard) = state.background_tasks.lock() {
        guard.push(orchestrator);
    }
}

fn initialize_app_state(app: &AppHandle) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("failed to resolve app_data_dir: {e}"))?;
    let audio_dir = app_data_dir.join("audio");
    let clips_dir = app_data_dir.join("clips");
    let exports_dir = app_data_dir.join("exports");
    let packs_dir = app_data_dir.join("packs");
    let upload_dir = app_data_dir.join("uploads");
    let db_path = app_data_dir.join("klipdeck.db");

    std::fs::create_dir_all(&app_data_dir)
        .map_err(|e| format!("failed to create app_data_dir: {e}"))?;

    let db = Database::open(&db_path).map_err(|e| format!("failed to open SQLite DB: {e}"))?;

    let rnnoise_enabled = db
        .get_setting(SETTING_RNNOISE_ENABLED)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(true);

    let mut profiles = db
        .list_profiles()
        .map_err(|e| format!("failed to list profiles: {e}"))?;
    for profile in &mut profiles {
        for board in &mut profile.boards {
            for pad in &mut board.pads {
                if let Some(repaired_title) =
                    repair_legacy_upload_title(&pad.title, &pad.file_path)
                {
                    pad.title = repaired_title;
                    if let Err(err) = db.upsert_pad(pad) {
                        warn!("failed to clean up legacy upload prefix for '{}': {err}", pad.id);
                    }
                }
            }
        }
    }
    if profiles.is_empty() {
        let default_profile = BoardProfile {
            id: "profile-default".to_string(),
            name: "Default".to_string(),
            description: "Default KlipDeck studio profile".to_string(),
            auto_ducking_enabled: true,
            ducking_attenuation_db: DEFAULT_DUCKING_DB,
            ptt_enabled: false,
            ptt_key: None,
            window_match_pattern: None,
            boards: vec![Board {
                id: "board-main".to_string(),
                profile_id: "profile-default".to_string(),
                name: "Main Board".to_string(),
                sort_order: 0,
                pads: Vec::new(),
            }],
        };
        db.upsert_profile(&default_profile, 0)
            .map_err(|e| format!("failed to initialize default profile: {e}"))?;
        profiles.push(default_profile);
    }

    let saved_profile_id = db
        .get_setting(SETTING_ACTIVE_PROFILE_ID)
        .ok()
        .flatten()
        .unwrap_or_default();
    let active_profile_id = if profiles.iter().any(|p| p.id == saved_profile_id) {
        saved_profile_id
    } else {
        profiles[0].id.clone()
    };

    let saved_board_id = db
        .get_setting(SETTING_ACTIVE_BOARD_ID)
        .ok()
        .flatten()
        .unwrap_or_default();
    let active_profile = profiles
        .iter()
        .find(|p| p.id == active_profile_id)
        .unwrap_or(&profiles[0]);
    let active_board_id = if active_profile.boards.iter().any(|b| b.id == saved_board_id) {
        saved_board_id
    } else {
        active_profile
            .boards
            .first()
            .map(|b| b.id.clone())
            .unwrap_or_default()
    };

    let bus_states: Vec<BusGainState> = db
        .get_setting(SETTING_BUS_STATES)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .filter(|v: &Vec<BusGainState>| !v.is_empty())
        .unwrap_or_else(default_bus_states);

    let auto_ducking_enabled = db
        .get_setting(SETTING_AUTO_DUCKING_ENABLED)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(active_profile.auto_ducking_enabled);

    let ducking_attenuation_db = db
        .get_setting(SETTING_DUCKING_ATTENUATION_DB)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(active_profile.ducking_attenuation_db);

    let mut ptt_config: ptt::PttConfig = db
        .get_setting(SETTING_PTT_CONFIG)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    if ptt_config.anti_cheat_advisory.trim().is_empty() {
        ptt_config.anti_cheat_advisory = ptt::ANTI_CHEAT_ADVISORY.to_string();
    }
    let mut ptt_engine = ptt::PttEngine::new(ptt_config);
    ptt_engine.set_active_profile(Some(active_profile_id.clone()), Instant::now());

    let auto_profile_rules: Vec<ptt::AutoProfileRule> = db
        .get_setting(SETTING_AUTO_PROFILE_RULES)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_else(ptt::default_auto_profile_rules);
    let auto_profile_matcher = ptt::AutoProfileMatcher::new(auto_profile_rules);
    let initial_shortcut_settings = shortcuts::load_shortcut_settings(&db);

    // Boot AudioMixer + LiveClipper + OS AudioBackend (graceful fallback in headless CI).
    let (mut mixer, control) = AudioMixer::new_pair();
    mixer.set_denoiser_enabled(rnnoise_enabled);
    let telemetry = Arc::clone(&control.telemetry);
    let (clipper, clipper_tap) = LiveClipper::with_lockfree_tap();

    // Forward MixerCommands via a single-owner forwarder task fed by non-blocking mpsc::try_send.
    let (mixer_cmd_tx, mixer_cmd_rx) = mpsc::channel::<MixerCommand>(512);
    let (forwarder_shutdown_tx, forwarder_shutdown_rx) = watch::channel(false);
    let forwarder_handle = tauri::async_runtime::spawn(async move {
        let mut rx = mixer_cmd_rx;
        let mut prod = control.cmd_tx;
        let mut shutdown = forwarder_shutdown_rx;
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                maybe_cmd = rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    if ringbuf::traits::Producer::try_push(&mut prod, cmd).is_err() {
                        warn!("audio mixer command ringbuffer full; dropping command");
                    }
                }
            }
        }
    });

    // Apply initial persisted mixer bus gains & ducking state.
    for bus in &bus_states {
        let _ = mixer_cmd_tx.try_send(MixerCommand::SetBusGain {
            bus: bus.bus,
            gain_db: bus.gain_db,
            muted: bus.muted,
        });
    }
    let _ = mixer_cmd_tx.try_send(MixerCommand::SetAutoDucking {
        enabled: auto_ducking_enabled,
        attenuation_db: ducking_attenuation_db,
    });

    let mut initial_health = AudioHealthSnapshot::default();

    #[cfg(target_os = "linux")]
    let (backend_handle, server_watchdog, server_silent_zero) = {
        let mut pw = klipdeck_audio::linux_pipewire::PipeWireBackend::with_mixer(
            mixer,
            None,
            Some(clipper_tap),
        );
        let wd = Some(Arc::clone(pw.watchdog()));
        let sz = Some(Arc::clone(pw.silent_zero_detector()));
        let started = match pw.start(AudioBackendConfig::default()) {
            Ok(()) => {
                eprintln!(
                    "[klipdeck] PipeWire audio backend started cleanly (watchdog={:?})",
                    pw.watchdog().status()
                );
                info!("PipeWire audio backend started cleanly");
                true
            }
            Err(err) => {
                eprintln!("[klipdeck] PipeWire audio backend unavailable ({err}); continuing in silent/headless dummy clock mode");
                warn!("PipeWire audio backend unavailable (continuing in silent/headless mode): {err}");
                initial_health.watchdog_state = WatchdogState::FallbackDummyClock;
                initial_health.error_message = Some(err.to_string());
                false
            }
        };
        (PlatformBackendHandle { inner: pw, started }, wd, sz)
    };

    #[cfg(target_os = "windows")]
    let (backend_handle, server_watchdog, server_silent_zero) = {
        let mut wasapi = klipdeck_audio::windows_wasapi::WasapiBackend::with_mixer_and_clipper(
            mixer,
            Some(clipper_tap),
        );
        let wd = Some(Arc::clone(wasapi.watchdog()));
        let sz = Some(Arc::clone(wasapi.silent_zero_detector()));
        let started = match wasapi.start(AudioBackendConfig::default()) {
            Ok(()) => {
                info!("WASAPI audio backend started cleanly");
                true
            }
            Err(err) => {
                warn!("WASAPI audio backend unavailable (continuing in silent/headless mode): {err}");
                initial_health.watchdog_state = WatchdogState::FallbackDummyClock;
                initial_health.error_message = Some(err.to_string());
                false
            }
        };
        (
            PlatformBackendHandle {
                inner: wasapi,
                started,
            },
            wd,
            sz,
        )
    };

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let (backend_handle, server_watchdog, server_silent_zero) = {
        drop(mixer);
        drop(clipper_tap);
        initial_health.watchdog_state = WatchdogState::FallbackDummyClock;
        initial_health.error_message = Some("Unsupported OS audio backend".to_string());
        (
            PlatformBackendHandle {
                _phantom: (),
                started: false,
            },
            None,
            None,
        )
    };

    let initial_snapshot = StateSyncSnapshot {
        profiles: profiles.clone(),
        active_profile_id: active_profile_id.clone(),
        active_board_id: active_board_id.clone(),
        bus_states: bus_states.clone(),
        auto_ducking_enabled,
        ducking_active: false,
        active_pads: Vec::new(),
    };

    // Start embedded Axum server on 0.0.0.0:47821 (with ephemeral fallback if port is occupied).
    let server_res = tauri::async_runtime::block_on(async {
        let primary_cfg = ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DEFAULT_SERVER_PORT),
            enable_mdns: true,
            mdns_instance_name: "KlipDeck".to_string(),
            session_token_override: None,
            upload_dir: upload_dir.clone(),
            mixer_cmd_prod: None,
            mixer_telemetry: Some(Arc::clone(&telemetry)),
            watchdog: server_watchdog.clone(),
            silent_zero_detector: server_silent_zero.clone(),
            initial_state: initial_snapshot.clone(),
            initial_health: initial_health.clone(),
            ..ServerConfig::default()
        };

        match start_server(primary_cfg).await {
            Ok(h) => Ok(h),
            Err(err) => {
                warn!("failed to bind port {DEFAULT_SERVER_PORT}: {err}; retrying ephemeral port");
                let fallback_cfg = ServerConfig {
                    bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
                    enable_mdns: true,
                    mdns_instance_name: "KlipDeck".to_string(),
                    session_token_override: None,
                    upload_dir,
                    mixer_cmd_prod: None,
                    mixer_telemetry: Some(Arc::clone(&telemetry)),
                    watchdog: server_watchdog,
                    silent_zero_detector: server_silent_zero,
                    initial_state: initial_snapshot,
                    initial_health: initial_health.clone(),
                    ..ServerConfig::default()
                };
                start_server(fallback_cfg).await
            }
        }
    });

    let (server_handle_opt, cmd_rx_opt) = match server_res {
        Ok(mut handle) => {
            eprintln!(
                "[klipdeck] Embedded Axum pairing/WS server listening on port {}",
                handle.port()
            );
            let rx = handle.take_command_receiver();
            (Some(handle), rx)
        }
        Err(err) => {
            eprintln!("[klipdeck] Embedded Axum server failed to start: {err}");
            warn!("embedded Axum server failed to start: {err}");
            (None, None)
        }
    };

    // Register global-shortcut plugin inside setup so Wayland/headless failures never crash the app.
    let global_shortcuts_available = match app.plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_handler(|app_handle, shortcut, event| {
                let state = Arc::clone(&*app_handle.state::<Arc<AppState>>());
                if state.shortcut_recording_mode.load(Ordering::Acquire) {
                    return;
                }
                let sc_id = shortcut.id();
                let action = state
                    .shortcut_map
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&sc_id).cloned());
                let Some(act) = action else {
                    return;
                };

                match event.state {
                    ShortcutState::Pressed => {
                        let is_new_press = state
                            .pressed_shortcuts
                            .lock()
                            .map(|mut set| set.insert(sc_id))
                            .unwrap_or(true);
                        if !is_new_press {
                            return;
                        }
                        let app_c = app_handle.clone();
                        tauri::async_runtime::spawn(async move {
                            match act {
                                shortcuts::ShortcutAction::ToggleGlobalShortcuts => {
                                    let _ = state.exec_toggle_global_shortcuts(&app_c).await;
                                }
                                shortcuts::ShortcutAction::PanicStopAll => {
                                    let _ = state.exec_panic_stop_all(&app_c).await;
                                }
                                shortcuts::ShortcutAction::TriggerPad(pad_id) => {
                                    let _ = state.exec_trigger_pad(&app_c, pad_id).await;
                                }
                            }
                        });
                    }
                    ShortcutState::Released => {
                        if let Ok(mut set) = state.pressed_shortcuts.lock() {
                            set.remove(&sc_id);
                        }
                        if let shortcuts::ShortcutAction::TriggerPad(pad_id) = act {
                            let app_c = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = state.exec_release_pad(&app_c, pad_id).await;
                            });
                        }
                    }
                }
            })
            .build(),
    ) {
        Ok(()) => true,
        Err(err) => {
            warn!("global shortcuts unavailable on this display server (continuing): {err}");
            false
        }
    };

    let state = Arc::new(AppState {
        app_data_dir,
        audio_dir,
        clips_dir,
        exports_dir,
        packs_dir,
        db: StdMutex::new(db),
        clipper: AsyncMutex::new(clipper),
        mixer_cmd_tx,
        telemetry,
        retired_rx: StdMutex::new(control.retired_rx),
        engine: AsyncRwLock::new(RuntimeEngineState {
            profiles,
            active_profile_id,
            active_board_id,
            bus_states,
            auto_ducking_enabled,
            ducking_attenuation_db,
            rnnoise_enabled,
            active_pads: Vec::new(),
            header_cache: HashMap::new(),
            health: initial_health,
        }),
        active_tails: AsyncMutex::new(Vec::new()),
        server: AsyncMutex::new(server_handle_opt),
        backend: StdMutex::new(backend_handle),
        ptt_engine: StdMutex::new(ptt_engine),
        auto_profile_matcher: StdMutex::new(auto_profile_matcher),
        shortcut_settings: StdMutex::new(initial_shortcut_settings.clone()),
        shortcut_recording_mode: AtomicBool::new(false),
        shortcut_issues: StdMutex::new(Vec::new()),
        shortcut_map: StdMutex::new(HashMap::new()),
        pressed_shortcuts: StdMutex::new(HashSet::new()),
        global_shortcuts_available: AtomicBool::new(global_shortcuts_available),
        tray_toggle_item: StdMutex::new(None),
        tray_icon: StdMutex::new(None),
        forwarder_shutdown_tx,
        background_tasks: StdMutex::new(Vec::new()),
        cleaned_up: AtomicBool::new(false),
    });

    app.manage(Arc::clone(&state));
    setup_tray(app, &state, &initial_shortcut_settings)
        .map_err(|e| format!("failed to build system tray: {e}"))?;
    spawn_background_orchestration(app.clone(), state, cmd_rx_opt, Some(forwarder_handle));

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .setup(|app| {
            initialize_app_state(app.handle())
                .map_err(|e| Box::new(std::io::Error::other(e)) as Box<dyn std::error::Error>)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_initial_state,
            get_audio_health,
            get_rnnoise_enabled,
            dispatch_command,
            trigger_pad,
            release_pad,
            stop_pad,
            panic_stop_all,
            set_bus_gain,
            set_auto_ducking,
            set_rnnoise_enabled,
            request_clip_snapshot,
            save_trimmed_clip,
            list_profiles,
            save_profile,
            delete_profile,
            save_board,
            set_active_board,
            rename_pad,
            get_shortcut_settings,
            set_global_shortcuts_enabled,
            set_toggle_hotkeys_shortcut,
            set_hotkey_toggle_chime_enabled,
            set_pad_hotkey,
            set_shortcut_recording_mode,
            update_pad_metadata,
            delete_pad,
            import_audio_file,
            import_audio_bytes,
            export_klipdeck_pack,
            import_klipdeck_pack,
            import_klipdeck_pack_bytes,
            get_pairing_info,
            rotate_pairing_token,
            list_paired_devices,
            revoke_paired_device,
            enable_usb_bridge,
            run_audio_health_check,
            get_ptt_config,
            set_ptt_config,
            get_auto_profile_rules,
            set_auto_profile_rules,
        ])
        .build(tauri::generate_context!())
        .expect("error while building KlipDeck Tauri application");

    app.run(|app_handle, event| match event {
        RunEvent::ExitRequested { .. } | RunEvent::Exit => {
            if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                state.shutdown_blocking();
            }
        }
        _ => {}
    });
}

#[cfg(test)]
mod upload_naming_tests {
    use super::*;

    #[test]
    fn extract_and_derive_original_filename_avoids_upload_staging_prefix() {
        let tmp_path = Path::new("/tmp/upload-18f12212e873503b-1_Hindi_Meme_Abey_Saale.mp3");
        let raw_name = strip_upload_staging_prefix(extract_original_filename(
            "Hindi Meme Abey Saale.mp3",
            tmp_path,
        ));
        assert_eq!(raw_name, "Hindi Meme Abey Saale.mp3");

        let (safe_name, ext) = sanitize_upload_filename(raw_name).expect("valid filename");
        assert_eq!(ext, "mp3");
        assert_eq!(safe_name, "Hindi_Meme_Abey_Saale.mp3");
        assert_eq!(
            derive_original_pad_title(raw_name, &safe_name),
            "Hindi Meme Abey Saale"
        );
    }

    #[test]
    fn strip_upload_staging_prefix_strips_when_fallback_path_is_staged() {
        assert_eq!(
            strip_upload_staging_prefix("upload-18f12212e873503b-1_Air_Horn.mp3"),
            "Air_Horn.mp3"
        );
        assert_eq!(
            strip_upload_staging_prefix("upload_custom_track.mp3"),
            "upload_custom_track.mp3"
        );
    }

    #[test]
    fn repair_legacy_upload_title_only_fixes_matching_upload_token() {
        let repaired = repair_legacy_upload_title(
            "upload 18f12212e873503b 1 Hindi Meme Abey Saale",
            "/home/user/.local/share/klipdeck/audio/pad-18f12212e873503b-2_upload-18f12212e873503b-1_Hindi_Meme_Abey_Saale.mp3",
        );
        assert_eq!(repaired.as_deref(), Some("Hindi Meme Abey Saale"));

        assert_eq!(
            repair_legacy_upload_title(
                "upload showcase clip",
                "/home/user/.local/share/klipdeck/audio/pad-abc-1_upload_showcase_clip.mp3"
            ),
            None
        );
    }
}
