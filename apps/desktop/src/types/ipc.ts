import type { WatchdogState } from '@klipdeck/shared-ui';

export type ImportStage = 'decoding' | 'normalizing' | 'saving' | 'done' | 'error';

export interface ImportProgressEvent {
  file_path: string;
  pad_id?: string | null;
  stage: ImportStage;
  progress: number;
  error?: string | null;
}

export interface ClipSnapshotDto {
  clip_id: string;
  duration_ms: number;
  peak_waveform: number[];
  sample_rate_hz: number;
}

export type AdbDeviceState = 'device' | 'unauthorized' | 'offline' | string;

export interface AdbDevice {
  serial: string;
  state: AdbDeviceState;
}

export type AdbBridgeStatus =
  | 'ready'
  | 'adb_not_found'
  | 'no_devices'
  | 'unauthorized'
  | 'error';

export interface AdbBridgeReport {
  status: AdbBridgeStatus;
  port: number;
  devices: AdbDevice[];
  message: string;
}

export interface PairedDeviceInfo {
  device_id: string;
  label: string;
  created_at_ms: number;
}

export interface PairingInfoDto {
  port: number;
  token: string;
  lan_url?: string | null;
  lan_qr_svg?: string | null;
  usb_url: string;
  usb_qr_svg: string;
  vpn_detected: boolean;
  vpn_interfaces: string[];
  vpn_warning?: string | null;
  active_clients: number;
  adb_status: AdbBridgeStatus;
  adb_message: string;
  token_consumed: boolean;
  paired_devices: PairedDeviceInfo[];
}

export type PreviewMode = 'loading' | 'empty' | 'error' | 'demo';

export type AudioHealthOverallStatus = 'healthy' | 'warning' | 'error';

export interface DiscordChecklistItem {
  id: string;
  title: string;
  recommended_setting: string;
  why: string;
  completed: boolean;
}

export interface AudioHealthReport {
  overall_status: AudioHealthOverallStatus;
  virtual_mic_detected: boolean;
  virtual_mic_name: string | null;
  virtual_mic_details: string;
  watchdog_state: WatchdogState;
  silent_zero_mic_detected: boolean;
  bluetooth_hfp_detected: boolean;
  bluetooth_hfp_details: string | null;
  exclusive_mode_risk: boolean;
  exclusive_mode_details: string | null;
  diagnostic_tone_played: boolean;
  loopback_verified: boolean;
  sample_rate_hz: number;
  discord_checklist: DiscordChecklistItem[];
  remediation_steps: string[];
}

export interface PttConfig {
  enabled: boolean;
  enabled_profile_ids: string[];
  ptt_key: string | null;
  release_tail_ms: number;
  anti_cheat_advisory: string;
  acknowledged_advisory: boolean;
}

export interface AutoProfileRule {
  id: string;
  app_name: string;
  window_title_pattern: string;
  target_profile_id: string;
  enabled: boolean;
}

export interface AutoProfileSwitchEvent {
  matched_rule_id: string;
  app_name: string;
  window_title: string;
  target_profile_id: string;
}

export type ShortcutErrorKind =
  | 'conflict_pad'
  | 'reserved_app'
  | 'reserved_system'
  | 'invalid_format'
  | 'os_registration_failed'
  | 'not_found';

export interface ShortcutRegistrationIssue {
  target: string;
  label: string;
  shortcut: string;
  kind: ShortcutErrorKind;
  message: string;
}

export interface ShortcutSettings {
  global_shortcuts_enabled: boolean;
  toggle_hotkeys_shortcut: string | null;
  hotkey_toggle_chime_enabled: boolean;
  panic_shortcut: string;
  recording_mode: boolean;
  os_supported: boolean;
  registration_errors: ShortcutRegistrationIssue[];
}

export interface ShortcutCommandError {
  kind: ShortcutErrorKind;
  message: string;
  conflict_pad_id?: string | null;
  conflict_pad_title?: string | null;
  shortcut?: string | null;
}
