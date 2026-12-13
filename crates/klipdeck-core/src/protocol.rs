//! Canonical shared protocol contracts between the Rust core/server and TypeScript UIs.
//!
//! LOCKED after Milestone 2. Any wire change here must be mirrored identically in
//! `packages/shared-ui/src/types/protocol.ts`.

use serde::{Deserialize, Serialize};

/// Playback trigger behavior for a sound pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlayMode {
    /// Plays from the start to completion; re-triggering overlaps a new voice.
    OneShot,
    /// Stops any active voice for this pad (with 5 ms de-click fade) and restarts from frame 0.
    Restart,
    /// Toggles playback on/off with 5 ms de-click fade when stopping.
    Toggle,
    /// Plays while held; stops with 5 ms de-click fade on `ReleasePad`.
    Hold,
    /// Loops continuously (between optional `loop_start_ms` and `loop_end_ms`) until stopped/choked.
    Loop,
}

/// Logical mixer bus a pad routes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadBus {
    Sfx,
    Ambience,
}

/// All audio mixer buses exposed in UI faders and meters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusId {
    Mic,
    Ambience,
    Sfx,
    Monitor,
}

/// Semantic category tag used for UI filtering and quick-search badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadCategory {
    Stinger,
    Reaction,
    Ambience,
    Combat,
    Utility,
}

/// Audio backend watchdog health state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WatchdogState {
    Active,
    FallbackDummyClock,
    Rebinding,
}

/// Persistent sound pad configuration and pre-computed audio metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoundPad {
    pub id: String,
    pub board_id: String,
    pub title: String,
    pub file_path: String,
    pub mode: PlayMode,
    pub bus: PadBus,
    pub category: PadCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choke_group: Option<String>,
    /// Gain offset in dB required to normalize integrated loudness to -14.0 LUFS.
    pub lufs_gain_db: f32,
    /// Raw integrated loudness measured by EBU R128 in LUFS.
    pub measured_lufs: f32,
    /// Per-pad user trim adjustment in dB (0.0 dB default).
    pub user_gain_db: f32,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_start_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_end_ms: Option<u64>,
    /// Normalized [0.0, 1.0] peak amplitude bars for compact waveform rendering.
    pub peak_waveform: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub sort_order: u32,
}

/// A named bank/page of pads belonging to a profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Board {
    pub id: String,
    pub profile_id: String,
    pub name: String,
    pub sort_order: u32,
    pub pads: Vec<SoundPad>,
}

/// Top-level profile containing boards, auto-ducking config, and opt-in PTT settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardProfile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub auto_ducking_enabled: bool,
    pub ducking_attenuation_db: f32,
    pub ptt_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ptt_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_match_pattern: Option<String>,
    pub boards: Vec<Board>,
}

/// Current gain/mute state for a mixer bus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BusGainState {
    pub bus: BusId,
    pub gain_db: f32,
    pub muted: bool,
}

/// Runtime playback snapshot for an active voice/pad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadRuntimeState {
    pub pad_id: String,
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub started_at_ms: u64,
}

/// Real-time VU meter frame for a single bus (sent at ~20 Hz).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BusVuLevel {
    pub bus: BusId,
    pub peak_db_l: f32,
    pub peak_db_r: f32,
    pub rms_db_l: f32,
    pub rms_db_r: f32,
}

/// Commands sent from Desktop UI or Mobile PWA to the Rust backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ClientCommand {
    TriggerPad {
        pad_id: String,
    },
    ReleasePad {
        pad_id: String,
    },
    StopPad {
        pad_id: String,
    },
    PanicStopAll,
    SetBusGain {
        bus: BusId,
        gain_db: f32,
        muted: bool,
    },
    SetAutoDucking {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attenuation_db: Option<f32>,
    },
    RequestClipSnapshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    SaveTrimmedClip {
        start_ms: u64,
        end_ms: u64,
        title: String,
        board_id: String,
    },
}

/// Events broadcast from the Rust backend to connected Desktop/PWA clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerEvent {
    StateSync {
        profiles: Vec<BoardProfile>,
        active_profile_id: String,
        active_board_id: String,
        bus_states: Vec<BusGainState>,
        auto_ducking_enabled: bool,
        ducking_active: bool,
        active_pads: Vec<PadRuntimeState>,
    },
    PadProgress {
        pad_id: String,
        is_playing: bool,
        position_ms: u64,
        duration_ms: u64,
        started_at_ms: u64,
    },
    VuLevels {
        timestamp_ms: u64,
        buses: Vec<BusVuLevel>,
        ducking_active: bool,
    },
    ClipPreviewReady {
        clip_id: String,
        duration_ms: u64,
        peak_waveform: Vec<f32>,
        sample_rate_hz: u32,
    },
    AudioHealthStatus {
        silent_zero_mic_detected: bool,
        watchdog_state: WatchdogState,
        sample_rate_hz: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_device_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_device_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        virtual_mic_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_json_roundtrip_preserves_canonical_fields() {
        let cmd = ClientCommand::SetAutoDucking {
            enabled: true,
            attenuation_db: Some(-10.0),
        };
        let json = serde_json::to_string(&cmd).expect("serialize command");
        assert!(json.contains("\"type\":\"SetAutoDucking\""));
        let decoded: ClientCommand = serde_json::from_str(&json).expect("deserialize command");
        assert_eq!(cmd, decoded);

        let evt = ServerEvent::AudioHealthStatus {
            silent_zero_mic_detected: true,
            watchdog_state: WatchdogState::FallbackDummyClock,
            sample_rate_hz: 48_000,
            input_device_name: Some("USB Mic".to_string()),
            output_device_name: None,
            virtual_mic_name: Some("KlipDeck Virtual Mic".to_string()),
            error_message: None,
        };
        let evt_json = serde_json::to_string(&evt).expect("serialize event");
        assert!(evt_json.contains("\"silent_zero_mic_detected\":true"));
        assert!(evt_json.contains("\"watchdog_state\":\"FallbackDummyClock\""));
        let decoded_evt: ServerEvent =
            serde_json::from_str(&evt_json).expect("deserialize event");
        assert_eq!(evt, decoded_evt);
    }

    #[test]
    fn sound_pad_serializes_required_contract_fields() {
        let pad = SoundPad {
            id: "pad-1".to_string(),
            board_id: "board-1".to_string(),
            title: "Airhorn".to_string(),
            file_path: "audio/airhorn.wav".to_string(),
            mode: PlayMode::Restart,
            bus: PadBus::Sfx,
            category: PadCategory::Stinger,
            choke_group: Some("stingers".to_string()),
            lufs_gain_db: -2.5,
            measured_lufs: -11.5,
            user_gain_db: 0.0,
            duration_ms: 1400,
            loop_start_ms: Some(100),
            loop_end_ms: Some(1300),
            peak_waveform: vec![0.1, 0.8, 0.5],
            hotkey: Some("F1".to_string()),
            tags: vec!["hype".to_string()],
            sort_order: 0,
        };
        let json = serde_json::to_string(&pad).expect("serialize pad");
        for key in [
            "\"choke_group\"",
            "\"lufs_gain_db\"",
            "\"loop_start_ms\"",
            "\"loop_end_ms\"",
            "\"peak_waveform\"",
        ] {
            assert!(json.contains(key), "missing key {key} in {json}");
        }
        let decoded: SoundPad = serde_json::from_str(&json).expect("deserialize pad");
        assert_eq!(pad, decoded);
    }
}
