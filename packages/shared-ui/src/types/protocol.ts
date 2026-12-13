/**
 * Canonical shared protocol contracts mirrored from `crates/klipdeck-core/src/protocol.rs`.
 *
 * LOCKED after Milestone 2. Wire-level field names use `snake_case` to match serde serialization.
 */

import type { AudioBusId, PadCategory, PlayMode } from './ui';

export type { AudioBusId, PadCategory, PlayMode };

export type PadBus = 'sfx' | 'ambience';

export type BusId = AudioBusId;

export type WatchdogState = 'Active' | 'FallbackDummyClock' | 'Rebinding';

export interface SoundPad {
  id: string;
  board_id: string;
  title: string;
  file_path: string;
  mode: PlayMode;
  bus: PadBus;
  category: PadCategory;
  choke_group?: string;
  lufs_gain_db: number;
  measured_lufs: number;
  user_gain_db: number;
  duration_ms: number;
  loop_start_ms?: number;
  loop_end_ms?: number;
  peak_waveform: number[];
  hotkey?: string;
  tags: string[];
  sort_order: number;
}

export interface Board {
  id: string;
  profile_id: string;
  name: string;
  sort_order: number;
  pads: SoundPad[];
}

export interface BoardProfile {
  id: string;
  name: string;
  description: string;
  auto_ducking_enabled: boolean;
  ducking_attenuation_db: number;
  ptt_enabled: boolean;
  ptt_key?: string;
  window_match_pattern?: string;
  boards: Board[];
}

export interface BusGainState {
  bus: BusId;
  gain_db: number;
  muted: boolean;
}

export interface PadRuntimeState {
  pad_id: string;
  is_playing: boolean;
  position_ms: number;
  duration_ms: number;
  started_at_ms: number;
}

export interface BusVuLevel {
  bus: BusId;
  peak_db_l: number;
  peak_db_r: number;
  rms_db_l: number;
  rms_db_r: number;
}

export type ClientCommand =
  | { type: 'TriggerPad'; pad_id: string }
  | { type: 'ReleasePad'; pad_id: string }
  | { type: 'StopPad'; pad_id: string }
  | { type: 'PanicStopAll' }
  | { type: 'SetBusGain'; bus: BusId; gain_db: number; muted: boolean }
  | { type: 'SetAutoDucking'; enabled: boolean; attenuation_db?: number }
  | { type: 'RequestClipSnapshot'; duration_ms?: number }
  | { type: 'SaveTrimmedClip'; start_ms: number; end_ms: number; title: string; board_id: string };

export type ServerEvent =
  | {
      type: 'StateSync';
      profiles: BoardProfile[];
      active_profile_id: string;
      active_board_id: string;
      bus_states: BusGainState[];
      auto_ducking_enabled: boolean;
      ducking_active: boolean;
      active_pads: PadRuntimeState[];
    }
  | {
      type: 'PadProgress';
      pad_id: string;
      is_playing: boolean;
      position_ms: number;
      duration_ms: number;
      started_at_ms: number;
    }
  | {
      type: 'VuLevels';
      timestamp_ms: number;
      buses: BusVuLevel[];
      ducking_active: boolean;
    }
  | {
      type: 'ClipPreviewReady';
      clip_id: string;
      duration_ms: number;
      peak_waveform: number[];
      sample_rate_hz: number;
    }
  | {
      type: 'AudioHealthStatus';
      silent_zero_mic_detected: boolean;
      watchdog_state: WatchdogState;
      sample_rate_hz: number;
      input_device_name?: string;
      output_device_name?: string;
      virtual_mic_name?: string;
      error_message?: string;
    };
