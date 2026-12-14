import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import type {
  Board,
  BoardProfile,
  BusId,
  ClientCommand,
  PadBus,
  PadCategory,
  PlayMode,
  ServerEvent,
  SoundPad,
} from '@klipdeck/shared-ui';
import type {
  AdbBridgeReport,
  AudioHealthReport,
  AutoProfileRule,
  AutoProfileSwitchEvent,
  ClipSnapshotDto,
  ImportProgressEvent,
  PairedDeviceInfo,
  PairingInfoDto,
  PttConfig,
  ShortcutCommandError,
  ShortcutSettings,
} from '../types/ipc';

export function isTauriRuntime(): boolean {
  try {
    return isTauri();
  } catch {
    return false;
  }
}

export function parseShortcutCommandError(err: unknown): ShortcutCommandError | null {
  if (typeof err === 'object' && err !== null) {
    const rec = err as Record<string, unknown>;
    if (typeof rec.kind === 'string' && typeof rec.message === 'string') {
      return {
        kind: rec.kind as ShortcutCommandError['kind'],
        message: rec.message,
        conflict_pad_id:
          typeof rec.conflict_pad_id === 'string' ? rec.conflict_pad_id : undefined,
        conflict_pad_title:
          typeof rec.conflict_pad_title === 'string' ? rec.conflict_pad_title : undefined,
        shortcut: typeof rec.shortcut === 'string' ? rec.shortcut : undefined,
      };
    }
  }
  if (typeof err === 'string' && err.trim().startsWith('{')) {
    try {
      const parsed = JSON.parse(err) as unknown;
      return parseShortcutCommandError(parsed);
    } catch {
      return null;
    }
  }
  return null;
}

export function formatIpcError(err: unknown): string {
  const shortcutErr = parseShortcutCommandError(err);
  if (shortcutErr) {
    return shortcutErr.message;
  }
  if (typeof err === 'string' && err.trim().length > 0) {
    return err;
  }
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  if (
    typeof err === 'object' &&
    err !== null &&
    'message' in err &&
    typeof (err as { message?: unknown }).message === 'string'
  ) {
    return (err as { message: string }).message;
  }
  return 'Unexpected desktop IPC error.';
}

async function callCommand<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriRuntime()) {
    throw new Error('Desktop Tauri runtime is not active in this browser window.');
  }
  return invoke<T>(cmd, args);
}

export async function getInitialState(): Promise<Extract<ServerEvent, { type: 'StateSync' }>> {
  const event = await callCommand<ServerEvent>('get_initial_state');
  if (event.type !== 'StateSync') {
    throw new Error(`Unexpected get_initial_state payload: ${event.type}`);
  }
  return event;
}

export async function getAudioHealth(): Promise<
  Extract<ServerEvent, { type: 'AudioHealthStatus' }>
> {
  const event = await callCommand<ServerEvent>('get_audio_health');
  if (event.type !== 'AudioHealthStatus') {
    throw new Error(`Unexpected get_audio_health payload: ${event.type}`);
  }
  return event;
}

export async function dispatchCommand(command: ClientCommand): Promise<void> {
  await callCommand<void>('dispatch_command', { command });
}

export async function triggerPad(padId: string): Promise<void> {
  await callCommand<void>('trigger_pad', { padId });
}

export async function releasePad(padId: string): Promise<void> {
  await callCommand<void>('release_pad', { padId });
}

export async function stopPad(padId: string): Promise<void> {
  await callCommand<void>('stop_pad', { padId });
}

export async function panicStopAll(): Promise<void> {
  await callCommand<void>('panic_stop_all');
}

export async function setBusGain(bus: BusId, gainDb: number, muted: boolean): Promise<void> {
  await callCommand<void>('set_bus_gain', { bus, gainDb, muted });
}

export async function setAutoDucking(enabled: boolean, attenuationDb?: number): Promise<void> {
  await callCommand<void>('set_auto_ducking', {
    enabled,
    attenuationDb: attenuationDb ?? null,
  });
}

export async function getRnnoiseEnabled(): Promise<boolean> {
  return callCommand<boolean>('get_rnnoise_enabled');
}

export async function setRnnoiseEnabled(enabled: boolean): Promise<void> {
  await callCommand<void>('set_rnnoise_enabled', { enabled });
}

export async function requestClipSnapshot(durationMs?: number): Promise<ClipSnapshotDto> {
  return callCommand<ClipSnapshotDto>('request_clip_snapshot', {
    durationMs: durationMs ?? null,
  });
}

export async function saveTrimmedClip(params: {
  startMs: number;
  endMs: number;
  title: string;
  boardId: string;
}): Promise<SoundPad> {
  return callCommand<SoundPad>('save_trimmed_clip', {
    startMs: params.startMs,
    endMs: params.endMs,
    title: params.title,
    boardId: params.boardId,
  });
}

export async function listProfiles(): Promise<BoardProfile[]> {
  return callCommand<BoardProfile[]>('list_profiles');
}

export async function saveProfile(profile: BoardProfile): Promise<BoardProfile> {
  return callCommand<BoardProfile>('save_profile', { profile });
}

export async function deleteProfile(profileId: string): Promise<void> {
  await callCommand<void>('delete_profile', { profileId });
}

export async function saveBoard(board: Board): Promise<Board> {
  return callCommand<Board>('save_board', { board });
}

export async function setActiveBoard(profileId: string, boardId: string): Promise<void> {
  await callCommand<void>('set_active_board', { profileId, boardId });
}

export async function renamePad(padId: string, title: string): Promise<SoundPad> {
  return callCommand<SoundPad>('rename_pad', { padId, title });
}

export async function getShortcutSettings(): Promise<ShortcutSettings> {
  return callCommand<ShortcutSettings>('get_shortcut_settings');
}

export async function setGlobalShortcutsEnabled(enabled: boolean): Promise<ShortcutSettings> {
  return callCommand<ShortcutSettings>('set_global_shortcuts_enabled', { enabled });
}

export async function setToggleHotkeysShortcut(
  hotkey: string | null,
): Promise<ShortcutSettings> {
  return callCommand<ShortcutSettings>('set_toggle_hotkeys_shortcut', { hotkey });
}

export async function setHotkeyToggleChimeEnabled(enabled: boolean): Promise<ShortcutSettings> {
  return callCommand<ShortcutSettings>('set_hotkey_toggle_chime_enabled', { enabled });
}

export async function setShortcutRecordingMode(recording: boolean): Promise<ShortcutSettings> {
  return callCommand<ShortcutSettings>('set_shortcut_recording_mode', { recording });
}

export async function setPadHotkey(
  padId: string,
  hotkey: string | null,
  forceReassign = false,
): Promise<SoundPad> {
  return callCommand<SoundPad>('set_pad_hotkey', { padId, hotkey, forceReassign });
}

export async function updatePadMetadata(params: {
  padId: string;
  name: string;
  playMode: PlayMode;
  gainDb: number;
}): Promise<SoundPad> {
  return callCommand<SoundPad>('update_pad_metadata', {
    padId: params.padId,
    name: params.name,
    playMode: params.playMode,
    gainDb: params.gainDb,
  });
}

export async function deletePad(padId: string): Promise<void> {
  await callCommand<void>('delete_pad', { padId });
}

export async function listenShortcutSettingsChanged(
  handler: (settings: ShortcutSettings) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<ShortcutSettings>('klipdeck://shortcut-settings-changed', (event) => {
    handler(event.payload);
  });
}

export interface ImportAudioOptions {
  boardId: string;
  title?: string;
  mode?: PlayMode;
  bus?: PadBus;
  category?: PadCategory;
}

export async function importAudioFile(
  filePath: string,
  options: ImportAudioOptions,
): Promise<SoundPad> {
  return callCommand<SoundPad>('import_audio_file', {
    filePath,
    boardId: options.boardId,
    title: options.title ?? null,
    mode: options.mode ?? null,
    bus: options.bus ?? null,
    category: options.category ?? null,
  });
}

export async function importAudioBytes(
  filename: string,
  bytes: Uint8Array | number[],
  options: ImportAudioOptions,
): Promise<SoundPad> {
  return callCommand<SoundPad>('import_audio_bytes', {
    filename,
    bytes: Array.isArray(bytes) ? bytes : Array.from(bytes),
    boardId: options.boardId,
    title: options.title ?? null,
    mode: options.mode ?? null,
    bus: options.bus ?? null,
    category: options.category ?? null,
  });
}

export async function exportKlipdeckPack(
  profileId: string,
  destPath?: string,
): Promise<string> {
  return callCommand<string>('export_klipdeck_pack', {
    profileId,
    destPath: destPath ?? null,
  });
}

export async function importKlipdeckPack(archivePath: string): Promise<BoardProfile> {
  return callCommand<BoardProfile>('import_klipdeck_pack', { archivePath });
}

export async function importKlipdeckPackBytes(
  filename: string,
  bytes: Uint8Array | number[],
): Promise<BoardProfile> {
  return callCommand<BoardProfile>('import_klipdeck_pack_bytes', {
    filename,
    bytes: Array.isArray(bytes) ? bytes : Array.from(bytes),
  });
}

export async function getPairingInfo(rotate = false): Promise<PairingInfoDto> {
  return callCommand<PairingInfoDto>('get_pairing_info', { rotate });
}

export async function rotatePairingToken(): Promise<PairingInfoDto> {
  return callCommand<PairingInfoDto>('rotate_pairing_token');
}

export async function listPairedDevices(): Promise<PairedDeviceInfo[]> {
  return callCommand<PairedDeviceInfo[]>('list_paired_devices');
}

export async function revokePairedDevice(deviceId: string): Promise<PairedDeviceInfo[]> {
  return callCommand<PairedDeviceInfo[]>('revoke_paired_device', { deviceId });
}

export async function enableUsbBridge(): Promise<AdbBridgeReport> {
  return callCommand<AdbBridgeReport>('enable_usb_bridge');
}

export async function runAudioHealthCheck(playTone = true): Promise<AudioHealthReport> {
  return callCommand<AudioHealthReport>('run_audio_health_check', { playTone });
}

export async function getPttConfig(): Promise<PttConfig> {
  return callCommand<PttConfig>('get_ptt_config');
}

export async function setPttConfig(config: PttConfig): Promise<PttConfig> {
  return callCommand<PttConfig>('set_ptt_config', { config });
}

export async function getAutoProfileRules(): Promise<AutoProfileRule[]> {
  return callCommand<AutoProfileRule[]>('get_auto_profile_rules');
}

export async function setAutoProfileRules(rules: AutoProfileRule[]): Promise<AutoProfileRule[]> {
  return callCommand<AutoProfileRule[]>('set_auto_profile_rules', { rules });
}

export async function listenAutoProfileSwitch(
  handler: (event: AutoProfileSwitchEvent) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<AutoProfileSwitchEvent>('klipdeck://auto-profile-switch', (event) => {
    handler(event.payload);
  });
}

export async function listenKlipdeckEvents(
  handler: (event: ServerEvent) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<ServerEvent>('klipdeck://event', (event) => {
    handler(event.payload);
  });
}

export async function listenImportProgress(
  handler: (event: ImportProgressEvent) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<ImportProgressEvent>('klipdeck://import-progress', (event) => {
    handler(event.payload);
  });
}

export interface NativeDropHandlers {
  onHoverChange: (hovering: boolean) => void;
  onDropPaths: (paths: string[]) => void;
}

export async function listenNativeFileDrop(handlers: NativeDropHandlers): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  try {
    return await getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type === 'enter' || event.payload.type === 'over') {
        handlers.onHoverChange(true);
      } else if (event.payload.type === 'leave') {
        handlers.onHoverChange(false);
      } else if (event.payload.type === 'drop') {
        handlers.onHoverChange(false);
        if (event.payload.paths.length > 0) {
          handlers.onDropPaths(event.payload.paths);
        }
      }
    });
  } catch {
    return () => {};
  }
}
