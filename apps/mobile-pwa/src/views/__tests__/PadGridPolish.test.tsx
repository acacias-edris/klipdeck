// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_THEME,
  THEME_STORAGE_KEY,
  applyTheme,
  getStoredTheme,
  type BoardProfile,
} from '@klipdeck/shared-ui';
import { OledDimOverlay } from '../../components/OledDimOverlay';
import {
  DEFAULT_AUDIO_HEALTH,
  DEFAULT_BUS_STATES,
  type VuLevelsEvent,
  type VuLevelsListener,
} from '../../hooks/useDeckSocket';
import { LiveClipperTrim } from '../LiveClipperTrim';
import { PadGrid } from '../PadGrid';

const SAMPLE_PROFILES: BoardProfile[] = [
  {
    id: 'prof-1',
    name: 'Stream',
    description: '',
    auto_ducking_enabled: true,
    ducking_attenuation_db: -10,
    ptt_enabled: false,
    boards: [
      {
        id: 'board-1',
        profile_id: 'prof-1',
        name: 'Main',
        sort_order: 0,
        pads: [
          {
            id: 'pad-1',
            board_id: 'board-1',
            title: 'Airhorn',
            file_path: 'airhorn.wav',
            mode: 'OneShot',
            bus: 'sfx',
            category: 'stinger',
            lufs_gain_db: 0,
            measured_lufs: -14,
            user_gain_db: 0,
            duration_ms: 1400,
            peak_waveform: [0.3, 0.8, 0.5],
            tags: [],
            sort_order: 0,
          },
        ],
      },
    ],
  },
];

function stubMatchMedia(reducedMotion: boolean) {
  vi.stubGlobal(
    'matchMedia',
    vi.fn((query: string) => ({
      matches: query === '(prefers-reduced-motion: reduce)' ? reducedMotion : false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  );
}

describe('Android PWA polish', () => {
  let container: HTMLDivElement;
  let root: Root;
  let metaThemeColor: HTMLMetaElement;

  beforeEach(() => {
    (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
      true;
    window.localStorage.clear();
    document.documentElement.removeAttribute('data-theme');

    metaThemeColor = document.createElement('meta');
    metaThemeColor.name = 'theme-color';
    metaThemeColor.content = '#000000';
    document.head.appendChild(metaThemeColor);

    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => {
      root.unmount();
    });
    container.remove();
    metaThemeColor.remove();
    vi.unstubAllGlobals();
  });

  it('applies Stage as the sole default theme and syncs meta theme-color + localStorage', () => {
    stubMatchMedia(false);
    window.localStorage.setItem(THEME_STORAGE_KEY, 'frosted');
    expect(getStoredTheme()).toBe('stage');

    const applied = applyTheme(getStoredTheme());
    expect(applied).toBe(DEFAULT_THEME);
    expect(document.documentElement.getAttribute('data-theme')).toBe('stage');
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('stage');
    expect(metaThemeColor.getAttribute('content')).toBe('#000000');

    const noop = () => {};
    const subscribeVuLevels = () => () => {};

    act(() => {
      root.render(
        createElement(PadGrid, {
          profiles: SAMPLE_PROFILES,
          activeProfileId: 'prof-1',
          activeBoardId: 'board-1',
          busStates: DEFAULT_BUS_STATES,
          autoDuckingEnabled: true,
          padRuntime: {},
          connectionStatus: 'connected',
          hasSyncedOnce: true,
          audioHealth: DEFAULT_AUDIO_HEALTH,
          clipModalOpen: false,
          clipPreview: null,
          clipStatus: 'idle',
          clipError: null,
          subscribeVuLevels,
          onTriggerPad: noop,
          onReleasePad: noop,
          onPlaybackComplete: noop,
          onPanicStop: noop,
          onSetBusGain: noop,
          onRequestClipSnapshot: noop,
          onSaveAndPlayClip: noop,
          onCloseClipper: noop,
          onReconnect: noop,
        }),
      );
    });

    const themeButtons = Array.from(container.querySelectorAll('button')).filter((btn) =>
      ['Obsidian', 'Slate', 'Stage', 'Frosted', 'M3E'].includes(btn.textContent ?? ''),
    );
    expect(themeButtons).toHaveLength(0);
  });

  it('triggers subtle haptics on pad trigger, panic stop, and clipper tap only when reduced motion is off', () => {
    const vibrateMock = vi.fn(() => true);
    Object.defineProperty(navigator, 'vibrate', {
      configurable: true,
      value: vibrateMock,
    });
    stubMatchMedia(false);

    const onTriggerPad = vi.fn();
    const onPanicStop = vi.fn();
    const onRequestClipSnapshot = vi.fn();
    const noop = () => {};

    act(() => {
      root.render(
        createElement(PadGrid, {
          profiles: SAMPLE_PROFILES,
          activeProfileId: 'prof-1',
          activeBoardId: 'board-1',
          busStates: DEFAULT_BUS_STATES,
          autoDuckingEnabled: true,
          padRuntime: {},
          connectionStatus: 'connected',
          hasSyncedOnce: true,
          audioHealth: DEFAULT_AUDIO_HEALTH,
          clipModalOpen: false,
          clipPreview: null,
          clipStatus: 'idle',
          clipError: null,
          subscribeVuLevels: () => () => {},
          onTriggerPad,
          onReleasePad: noop,
          onPlaybackComplete: noop,
          onPanicStop,
          onSetBusGain: noop,
          onRequestClipSnapshot,
          onSaveAndPlayClip: noop,
          onCloseClipper: noop,
          onReconnect: noop,
        }),
      );
    });

    const padBtn = container.querySelector('button[aria-label*="Airhorn"]') as HTMLButtonElement;
    const clipBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Clip Last 10s'),
    ) as HTMLButtonElement;
    const panicBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('PANIC STOP ALL'),
    ) as HTMLButtonElement;

    act(() => {
      padBtn.click();
      clipBtn.click();
      panicBtn.click();
    });

    expect(onTriggerPad).toHaveBeenCalledWith('pad-1');
    expect(onRequestClipSnapshot).toHaveBeenCalledTimes(1);
    expect(onPanicStop).toHaveBeenCalledTimes(1);
    expect(vibrateMock).toHaveBeenNthCalledWith(1, 12);
    expect(vibrateMock).toHaveBeenNthCalledWith(2, 10);
    expect(vibrateMock).toHaveBeenNthCalledWith(3, [20, 30, 20]);

    // Now verify prefers-reduced-motion suppresses haptics on a fresh mount
    vibrateMock.mockClear();
    stubMatchMedia(true);
    act(() => {
      root.unmount();
      root = createRoot(container);
      root.render(
        createElement(PadGrid, {
          profiles: SAMPLE_PROFILES,
          activeProfileId: 'prof-1',
          activeBoardId: 'board-1',
          busStates: DEFAULT_BUS_STATES,
          autoDuckingEnabled: true,
          padRuntime: {},
          connectionStatus: 'connected',
          hasSyncedOnce: true,
          audioHealth: DEFAULT_AUDIO_HEALTH,
          clipModalOpen: false,
          clipPreview: null,
          clipStatus: 'idle',
          clipError: null,
          subscribeVuLevels: () => () => {},
          onTriggerPad,
          onReleasePad: noop,
          onPlaybackComplete: noop,
          onPanicStop,
          onSetBusGain: noop,
          onRequestClipSnapshot,
          onSaveAndPlayClip: noop,
          onCloseClipper: noop,
          onReconnect: noop,
        }),
      );
    });

    const reducedPadBtn = container.querySelector('button[aria-label*="Airhorn"]') as HTMLButtonElement;
    const reducedClipBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Clip Last 10s'),
    ) as HTMLButtonElement;
    const reducedPanicBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('PANIC STOP ALL'),
    ) as HTMLButtonElement;

    act(() => {
      reducedPadBtn.click();
      reducedClipBtn.click();
      reducedPanicBtn.click();
    });
    expect(vibrateMock).not.toHaveBeenCalled();
  });

  it('keeps MobileMixerSheet isolated from PadGrid during 20 Hz VuLevels updates', () => {
    stubMatchMedia(false);
    const listeners = new Set<VuLevelsListener>();
    const subscribeVuLevels = (listener: VuLevelsListener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    };
    const noop = () => {};

    act(() => {
      root.render(
        createElement(PadGrid, {
          profiles: SAMPLE_PROFILES,
          activeProfileId: 'prof-1',
          activeBoardId: 'board-1',
          busStates: DEFAULT_BUS_STATES,
          autoDuckingEnabled: true,
          padRuntime: {},
          connectionStatus: 'connected',
          hasSyncedOnce: true,
          audioHealth: DEFAULT_AUDIO_HEALTH,
          clipModalOpen: false,
          clipPreview: null,
          clipStatus: 'idle',
          clipError: null,
          subscribeVuLevels,
          onTriggerPad: noop,
          onReleasePad: noop,
          onPlaybackComplete: noop,
          onPanicStop: noop,
          onSetBusGain: noop,
          onRequestClipSnapshot: noop,
          onSaveAndPlayClip: noop,
          onCloseClipper: noop,
          onReconnect: noop,
        }),
      );
    });

    const mixerToggle = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Touch Mixer'),
    ) as HTMLButtonElement;

    act(() => {
      mixerToggle.click();
    });

    expect(listeners.size).toBe(1);
    const frame: VuLevelsEvent = {
      type: 'VuLevels',
      timestamp_ms: 1000,
      ducking_active: true,
      buses: [{ bus: 'mic', peak_db_l: -12, peak_db_r: -12, rms_db_l: -18, rms_db_r: -18 }],
    };

    act(() => {
      listeners.forEach((fn) => fn(frame));
    });

    expect(container.textContent).toContain('Ducking -10 dB');
  });

  it('renders LiveClipperTrim without eyebrow kicker and displays tabular ms readouts', () => {
    stubMatchMedia(false);
    const onClose = vi.fn();
    const onSaveAndPlay = vi.fn();

    act(() => {
      root.render(
        createElement(LiveClipperTrim, {
          isOpen: true,
          status: 'idle',
          clipPreview: {
            clipId: 'clip-1',
            durationMs: 10000,
            peakWaveform: [0.2, 0.5, 0.9, 0.4],
            sampleRateHz: 48000,
          },
          activeBoardId: 'board-1',
          activeBoardName: 'Main',
          onRetrySnapshot: vi.fn(),
          onSaveAndPlay,
          onClose,
        }),
      );
    });

    expect(container.textContent).not.toContain('3-Tap Live Friend Clipper');
    expect(container.textContent).toContain('0 ms');
    expect(container.textContent).toContain('10000 ms');

    const titleInput = container.querySelector('#clipper-pad-title') as HTMLInputElement;
    expect(titleInput.getAttribute('autocomplete')).toBe('off');
  });

  it('activates OledDimOverlay after idle timeout and wakes cleanly on tap', () => {
    vi.useFakeTimers();
    const onDimChange = vi.fn();

    act(() => {
      root.render(
        createElement(OledDimOverlay, {
          enabled: true,
          idleTimeoutMs: 5000,
          onDimChange,
        }),
      );
    });

    expect(container.querySelector('[data-testid="oled-dim-overlay"]')).toBeNull();

    act(() => {
      vi.advanceTimersByTime(5000);
    });

    const overlay = container.querySelector('[data-testid="oled-dim-overlay"]') as HTMLButtonElement;
    expect(overlay).not.toBeNull();
    expect(onDimChange).toHaveBeenLastCalledWith(true);

    act(() => {
      overlay.click();
    });

    expect(container.querySelector('[data-testid="oled-dim-overlay"]')).toBeNull();
    expect(onDimChange).toHaveBeenLastCalledWith(false);
    vi.useRealTimers();
  });

  it('toggles MUTE on all 4 Touch Mixer buses while preserving gain dB and syncing from StateSync', () => {
    stubMatchMedia(false);
    const onSetBusGain = vi.fn();
    const noop = () => {};

    const initialBusStates = [
      { bus: 'mic' as const, gain_db: -2.0, muted: false },
      { bus: 'ambience' as const, gain_db: -6.5, muted: false },
      { bus: 'sfx' as const, gain_db: -1.5, muted: false },
      { bus: 'monitor' as const, gain_db: -4.0, muted: true },
    ];

    const renderWithBuses = (busStates: typeof initialBusStates) => {
      act(() => {
        root.render(
          createElement(PadGrid, {
            profiles: SAMPLE_PROFILES,
            activeProfileId: 'prof-1',
            activeBoardId: 'board-1',
            busStates,
            autoDuckingEnabled: true,
            padRuntime: {},
            connectionStatus: 'connected',
            hasSyncedOnce: true,
            audioHealth: DEFAULT_AUDIO_HEALTH,
            clipModalOpen: false,
            clipPreview: null,
            clipStatus: 'idle',
            clipError: null,
            subscribeVuLevels: () => () => {},
            onTriggerPad: noop,
            onReleasePad: noop,
            onPlaybackComplete: noop,
            onPanicStop: noop,
            onSetBusGain,
            onRequestClipSnapshot: noop,
            onSaveAndPlayClip: noop,
            onCloseClipper: noop,
            onReconnect: noop,
          }),
        );
      });
    };

    renderWithBuses(initialBusStates);

    const mixerToggle = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Touch Mixer'),
    ) as HTMLButtonElement;
    act(() => {
      mixerToggle.click();
    });

    const tapMute = (ariaName: string) => {
      const btn = container.querySelector(`button[aria-label="${ariaName}"]`) as HTMLButtonElement;
      expect(btn).not.toBeNull();
      act(() => {
        btn.click();
      });
    };

    // Tap MUTE on all 4 buses -> must send actual next muted boolean and preserve gain_db.
    tapMute('Mute Mic');
    expect(onSetBusGain).toHaveBeenLastCalledWith('mic', -2.0, true);

    tapMute('Mute Ambience');
    expect(onSetBusGain).toHaveBeenLastCalledWith('ambience', -6.5, true);

    tapMute('Mute SFX');
    expect(onSetBusGain).toHaveBeenLastCalledWith('sfx', -1.5, true);

    tapMute('Unmute Monitor');
    expect(onSetBusGain).toHaveBeenLastCalledWith('monitor', -4.0, false);

    // Unmuting SFX on second tap preserves its pre-mute -1.5 dB level.
    tapMute('Unmute SFX');
    expect(onSetBusGain).toHaveBeenLastCalledWith('sfx', -1.5, false);

    // Desktop StateSync pushing muted: true updates Android UI pressed state cleanly.
    renderWithBuses([
      { bus: 'mic', gain_db: -2.0, muted: true },
      { bus: 'ambience', gain_db: -6.5, muted: false },
      { bus: 'sfx', gain_db: -1.5, muted: false },
      { bus: 'monitor', gain_db: -4.0, muted: false },
    ]);

    const micMuteBtn = container.querySelector(
      'button[aria-label="Unmute Mic"]',
    ) as HTMLButtonElement;
    expect(micMuteBtn).not.toBeNull();
    expect(micMuteBtn.getAttribute('aria-pressed')).toBe('true');
  });
});
