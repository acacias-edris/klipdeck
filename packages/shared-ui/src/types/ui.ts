export type PlayMode = 'OneShot' | 'Restart' | 'Toggle' | 'Hold' | 'Loop';

export const PLAY_MODE_LABELS: Record<PlayMode, string> = {
  OneShot: '1-SHOT',
  Restart: 'RESTART',
  Toggle: 'TOGGLE',
  Hold: 'HOLD',
  Loop: 'LOOP',
};

export type PadCategory = 'stinger' | 'reaction' | 'ambience' | 'combat' | 'utility';

export type AudioBusId = 'mic' | 'ambience' | 'sfx' | 'monitor';

export type ViewPreviewState = 'default' | 'loading' | 'empty' | 'error';

export interface DeckPadItem {
  id: string;
  profileId: string;
  title: string;
  mode: PlayMode;
  bus: 'sfx' | 'ambience';
  category: PadCategory;
  chokeGroup?: string;
  lufs: number;
  gainDb: number;
  durationSec: number;
  peaks: number[];
  hotkey?: string;
  tags: string[];
  isPlaying?: boolean;
  progress?: number;
  startedAtMs?: number;
  triggerNonce?: number;
}

export interface DeckProfile {
  id: string;
  name: string;
  description: string;
  autoDuckingEnabled: boolean;
  pttEnabled: boolean;
  pads: DeckPadItem[];
}

export interface BusFaderState {
  id: AudioBusId;
  label: string;
  gainDb: number;
  muted: boolean;
  solo?: boolean;
  accent?: 'primary' | 'ambience' | 'success' | 'neutral';
  peakDbL: number;
  peakDbR: number;
  channels: 1 | 2;
}

export interface BusMeterState {
  id: AudioBusId;
  label: string;
  peakDbL: number;
  peakDbR: number;
  channels: 1 | 2;
}
