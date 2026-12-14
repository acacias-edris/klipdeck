//! Embedded local Axum `0.8.9` HTTP/WebSocket server, 256-bit QR session auth,
//! mDNS discovery, and USB ADB reverse fallback for KlipDeck.

pub mod discovery;
pub mod routes;
pub mod ws;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use klipdeck_audio::backend::{CallbackWatchdog, SilentZeroDetector};
use klipdeck_audio::mixer::{MixerCommand, MixerTelemetry};
use klipdeck_core::protocol::{ClientCommand, ServerEvent};
use ringbuf::HeapProd;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};

pub use discovery::{
    build_pairing_qr_bundle, check_adb_devices, constant_time_token_eq, detect_network,
    generate_qr_svg, generate_session_token, inspect_interfaces, is_vpn_interface_name,
    parse_adb_devices, setup_adb_reverse, AdbBridgeReport, AdbBridgeStatus, AdbDevice,
    AdbDeviceState, DiscoveryError, LanDetectionResult, MdnsAdvertiser, NetworkDiscoveryInfo,
    NetworkInterfaceInfo, PairingQrBundle, DEFAULT_SERVER_PORT, MDNS_SERVICE_TYPE,
    SESSION_TOKEN_BYTES, SESSION_TOKEN_HEX_LEN, VPN_INTERFACE_PREFIXES,
};
pub use routes::{build_router, mime_type_for_path, sanitize_upload_filename};
pub use ws::{
    AudioHealthSnapshot, ClipWaveformSnapshot, PairedDeviceInfo, PairedDeviceSession,
    RegisteredPadVoice, ServerState, StateSyncSnapshot, DEFAULT_HEARTBEAT_INTERVAL,
    DEFAULT_HEARTBEAT_TIMEOUT, DEFAULT_MAX_UPLOAD_BYTES, VU_BROADCAST_INTERVAL,
};

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("failed to bind TCP listener: {0}")]
    Bind(#[from] std::io::Error),
    #[error("discovery initialization error: {0}")]
    Discovery(#[from] DiscoveryError),
}

/// Configuration used to bootstrap the embedded KlipDeck HTTP/WebSocket server (ready for M5 Tauri).
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub enable_mdns: bool,
    pub mdns_instance_name: String,
    pub session_token_override: Option<String>,
    pub upload_dir: PathBuf,
    pub max_upload_bytes: usize,
    pub heartbeat_interval: Duration,
    pub heartbeat_timeout: Duration,
    pub mixer_cmd_prod: Option<HeapProd<MixerCommand>>,
    pub mixer_telemetry: Option<Arc<MixerTelemetry>>,
    pub watchdog: Option<Arc<CallbackWatchdog>>,
    pub silent_zero_detector: Option<Arc<SilentZeroDetector>>,
    pub initial_state: StateSyncSnapshot,
    pub initial_health: AudioHealthSnapshot,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DEFAULT_SERVER_PORT),
            enable_mdns: true,
            mdns_instance_name: "KlipDeck".to_string(),
            session_token_override: None,
            upload_dir: std::env::temp_dir().join("klipdeck-uploads"),
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
            heartbeat_timeout: DEFAULT_HEARTBEAT_TIMEOUT,
            mixer_cmd_prod: None,
            mixer_telemetry: None,
            watchdog: None,
            silent_zero_detector: None,
            initial_state: StateSyncSnapshot::default(),
            initial_health: AudioHealthSnapshot::default(),
        }
    }
}

/// Handle to a running KlipDeck embedded server instance with clean shutdown and event broadcast.
pub struct ServerHandle {
    state: Arc<ServerState>,
    port: u16,
    pairing_qr: PairingQrBundle,
    command_rx: Option<mpsc::Receiver<ClientCommand>>,
    mdns: Option<MdnsAdvertiser>,
    shutdown_tx: Option<watch::Sender<bool>>,
    tasks: Vec<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn session_token(&self) -> &str {
        &self.state.session_token
    }

    pub fn current_pairing_token(&self) -> Option<String> {
        self.state.current_pairing_token()
    }

    pub fn rotate_pairing_token(&self) -> Option<String> {
        self.state.rotate_pairing_token()
    }

    pub fn list_paired_devices(&self) -> Vec<PairedDeviceInfo> {
        self.state.list_paired_devices()
    }

    pub fn revoke_paired_device(&self, device_id: &str) -> bool {
        self.state.revoke_paired_device(device_id)
    }

    pub fn network_info(&self) -> &NetworkDiscoveryInfo {
        &self.pairing_qr.network
    }

    pub fn pairing_qr(&self) -> &PairingQrBundle {
        &self.pairing_qr
    }

    pub fn active_clients(&self) -> usize {
        self.state.active_client_count()
    }

    pub fn state(&self) -> &Arc<ServerState> {
        &self.state
    }

    /// Takes ownership of the decoded `ClientCommand` stream for M5 Tauri / audio orchestration.
    pub fn take_command_receiver(&mut self) -> Option<mpsc::Receiver<ClientCommand>> {
        self.command_rx.take()
    }

    /// Broadcasts a `ServerEvent` immediately to all connected WebSocket clients.
    pub fn broadcast_event(&self, event: ServerEvent) {
        self.state.broadcast_event(event);
    }

    /// Updates the stored `StateSyncSnapshot` and broadcasts `ServerEvent::StateSync` to all clients.
    pub fn sync_state(&self, snapshot: StateSyncSnapshot) {
        let evt = snapshot.to_server_event();
        if let Ok(mut guard) = self.state.state_snapshot.write() {
            *guard = snapshot;
        }
        self.state.broadcast_event(evt);
    }

    /// Updates the audio health snapshot and broadcasts `ServerEvent::AudioHealthStatus` to all clients.
    pub fn update_health(&self, health: AudioHealthSnapshot) {
        if let Ok(mut guard) = self.state.health_snapshot.write() {
            *guard = health;
        }
        let evt = self.state.current_audio_health().to_server_event();
        self.state.broadcast_event(evt);
    }

    /// Registers or updates a clip snapshot waveform so `GET /api/clips/{id}/waveform` serves it.
    pub fn register_clip_snapshot(&self, snapshot: ClipWaveformSnapshot) {
        if let Ok(mut guard) = self.state.clip_waveforms.write() {
            guard.insert(snapshot.clip_id.clone(), snapshot);
        }
    }

    /// Registers a pre-cached pad voice header so `ws.rs` can dispatch `TriggerPad` directly to the mixer.
    pub fn register_pad_voice(&self, voice: RegisteredPadVoice) {
        if let Ok(mut guard) = self.state.pad_voices.write() {
            guard.insert(voice.pad_id.clone(), voice);
        }
    }

    /// Cleanly tears down mDNS advertising, background tasks, and the Axum HTTP/WS listener.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(mdns) = self.mdns.take() {
            mdns.shutdown();
        }
        for handle in self.tasks.drain(..) {
            let _ = handle.await;
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(mdns) = self.mdns.take() {
            mdns.shutdown();
        }
    }
}

/// Starts the embedded KlipDeck HTTP/WebSocket server, mDNS advertiser, and 20 Hz VU broadcaster.
pub async fn start_server(mut config: ServerConfig) -> Result<ServerHandle, ServerError> {
    let token = match config.session_token_override.take() {
        Some(t) if !t.is_empty() => t,
        _ => generate_session_token()?,
    };

    let listener = TcpListener::bind(config.bind_addr).await?;
    let port = listener.local_addr()?.port();

    let pairing_qr = build_pairing_qr_bundle(port, &token)?;
    let mdns = if config.enable_mdns {
        match MdnsAdvertiser::start(
            port,
            &config.mdns_instance_name,
            pairing_qr.network.lan_ipv4,
        ) {
            Ok(adv) => Some(adv),
            Err(err) => {
                warn!("mDNS advertising unavailable (continuing with direct IP/USB QR): {err}");
                None
            }
        }
    } else {
        None
    };

    let (event_tx, _) = broadcast::channel::<ServerEvent>(512);
    let (client_cmd_tx, client_cmd_rx) = mpsc::channel::<ClientCommand>(512);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mut tasks = Vec::new();

    let mixer_cmd_tx = if let Some(prod) = config.mixer_cmd_prod.take() {
        let (tx, rx) = mpsc::channel::<MixerCommand>(512);
        tasks.push(ws::spawn_mixer_command_forwarder(
            rx,
            prod,
            shutdown_rx.clone(),
        ));
        Some(tx)
    } else {
        None
    };

    let telemetry = config
        .mixer_telemetry
        .take()
        .unwrap_or_else(|| Arc::new(MixerTelemetry::new()));

    let mut allowed_hosts = HashSet::new();
    allowed_hosts.insert("127.0.0.1".to_string());
    allowed_hosts.insert("localhost".to_string());
    allowed_hosts.insert("::1".to_string());
    if let Some(ip) = pairing_qr.network.lan_ipv4 {
        allowed_hosts.insert(ip.to_string().to_ascii_lowercase());
    }
    let (session_revoke_tx, _) = watch::channel(0_u64);

    let state = Arc::new(ServerState {
        session_token: token.clone(),
        pairing_bootstrap_token: RwLock::new(Some(token)),
        paired_devices: RwLock::new(HashMap::new()),
        session_revoke_tx,
        allowed_hosts: RwLock::new(allowed_hosts),
        bound_port: AtomicU16::new(port),
        active_clients: AtomicUsize::new(0),
        upload_dir: config.upload_dir,
        max_upload_bytes: config.max_upload_bytes,
        heartbeat_interval: config.heartbeat_interval,
        heartbeat_timeout: config.heartbeat_timeout,
        vpn_detected: AtomicBool::new(pairing_qr.network.vpn_detected),
        vpn_warning: RwLock::new(pairing_qr.network.vpn_warning.clone()),
        event_tx,
        client_cmd_tx,
        mixer_cmd_tx,
        telemetry,
        watchdog: config.watchdog,
        silent_zero_detector: config.silent_zero_detector,
        state_snapshot: RwLock::new(config.initial_state),
        health_snapshot: RwLock::new(config.initial_health),
        clip_waveforms: RwLock::new(HashMap::new()),
        pad_voices: RwLock::new(HashMap::new()),
        active_ws_tails: Mutex::new(Vec::new()),
    });

    tasks.push(ws::spawn_vu_broadcaster(
        Arc::clone(&state),
        shutdown_rx.clone(),
    ));

    let router = build_router(Arc::clone(&state));
    let mut serve_shutdown_rx = shutdown_rx;
    let serve_task = tokio::spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = serve_shutdown_rx.changed().await;
        });
        if let Err(err) = server.await {
            warn!("axum server exited with error: {err}");
        }
    });
    tasks.push(serve_task);

    info!(
        "KlipDeck server listening on port {port} (LAN IP: {:?}, VPN detected: {})",
        pairing_qr.network.lan_ipv4, pairing_qr.network.vpn_detected
    );

    Ok(ServerHandle {
        state,
        port,
        pairing_qr,
        command_rx: Some(client_cmd_rx),
        mdns,
        shutdown_tx: Some(shutdown_tx),
        tasks,
    })
}
