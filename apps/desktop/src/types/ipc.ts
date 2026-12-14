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
}

export type PreviewMode = 'loading' | 'empty' | 'error' | 'demo';
