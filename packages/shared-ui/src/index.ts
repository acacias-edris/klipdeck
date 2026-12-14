export { PadButton } from './components/PadButton';
export type { PadButtonProps } from './components/PadButton';

export { FaderSlider } from './components/FaderSlider';
export type { FaderSliderProps } from './components/FaderSlider';

export { VuMeter } from './components/VuMeter';
export type { VuMeterProps } from './components/VuMeter';

export { PanicBar } from './components/PanicBar';
export type { PanicBarProps } from './components/PanicBar';

export { ViewStateBanner } from './components/ViewStateBanner';
export type { ViewStateBannerProps } from './components/ViewStateBanner';

export { KlipDeckLogo } from './components/KlipDeckLogo';
export type { KlipDeckLogoProps } from './components/KlipDeckLogo';

export { HotkeyRecorder } from './components/HotkeyRecorder';
export type { HotkeyRecorderProps } from './components/HotkeyRecorder';

export {
  checkReservedShortcut,
  formatKeyboardEventToShortcut,
  formatShortcutBadge,
  isBareTypingKey,
  normalizeShortcutString,
  shortcutsMatch,
} from './utils/hotkeyUtils';
export type { ReservedShortcutCheckOptions, ShortcutKeyFormatResult } from './utils/hotkeyUtils';

export {
  DEFAULT_THEME,
  THEME_STORAGE_KEY,
  THEMES,
  applyTheme,
  getStoredTheme,
  isThemeId,
} from './theme';
export type { ThemeDefinition, ThemeId } from './theme';

export { usePrefersReducedMotion } from './hooks/usePrefersReducedMotion';
export { usePlayhead, computePlayheadProgress } from './hooks/usePlayhead';
export type { UsePlayheadOptions } from './hooks/usePlayhead';
export {
  useMeterBallistics,
  stepMeterBallistics,
  DEFAULT_METER_MIN_DB,
  DEFAULT_METER_MAX_DB,
  DEFAULT_METER_RELEASE_MS,
  DEFAULT_METER_PEAK_HOLD_MS,
} from './hooks/useMeterBallistics';
export type {
  MeterBallisticsConfig,
  MeterBallisticsState,
  UseMeterBallisticsOptions,
} from './hooks/useMeterBallistics';

export { PLAY_MODE_LABELS } from './types/ui';

export type {
  AudioBusId,
  BusFaderState,
  BusMeterState,
  DeckPadItem,
  DeckProfile,
  PadCategory,
  PlayMode,
  ViewPreviewState,
} from './types/ui';

export type {
  Board,
  BoardProfile,
  BusGainState,
  BusId,
  BusVuLevel,
  ClientCommand,
  PadBus,
  PadRuntimeState,
  ServerEvent,
  SoundPad,
  WatchdogState,
} from './types/protocol';
