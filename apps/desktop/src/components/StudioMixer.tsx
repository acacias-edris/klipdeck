import { memo, useCallback, useEffect, useRef, useState } from 'react';
import {
  FaderSlider,
  type BusFaderState,
  type BusGainState,
  type BusId,
  type BusVuLevel,
  type ServerEvent,
} from '@klipdeck/shared-ui';
import type { PreviewMode } from '../types/ipc';
import styles from './StudioMixer.module.css';

export type VuLevelsEvent = Extract<ServerEvent, { type: 'VuLevels' }>;

export interface StudioMixerProps {
  busStates: BusGainState[];
  autoDuckingEnabled: boolean;
  duckingAttenuationDb: number;
  initialDuckingActive: boolean;
  rnnoiseEnabled: boolean;
  isError: boolean;
  previewMode?: PreviewMode | null;
  demoActiveVoicesCount?: number;
  registerVuHandler: (handler: (event: VuLevelsEvent) => void) => () => void;
  onSetBusGain: (bus: BusId, gainDb: number, muted: boolean) => void;
  onToggleAutoDucking: () => void;
  onToggleRnnoise: () => void;
  onCloseDrawer?: () => void;
}

const BUS_META: Record<
  BusId,
  { label: string; accent: BusFaderState['accent']; channels: 1 | 2; defaultGainDb: number; defaultMuted: boolean }
> = {
  mic: { label: 'Mic', accent: 'success', channels: 1, defaultGainDb: 0, defaultMuted: false },
  ambience: {
    label: 'Ambience',
    accent: 'ambience',
    channels: 2,
    defaultGainDb: -6,
    defaultMuted: false,
  },
  sfx: { label: 'SFX', accent: 'primary', channels: 2, defaultGainDb: 0, defaultMuted: false },
  monitor: {
    label: 'Monitor',
    accent: 'neutral',
    channels: 2,
    defaultGainDb: -6,
    defaultMuted: true,
  },
};

const BUS_ORDER: BusId[] = ['mic', 'ambience', 'sfx', 'monitor'];

function buildInitialFaders(busStates: BusGainState[]): BusFaderState[] {
  const byId = new Map<BusId, BusGainState>();
  for (const state of busStates) {
    byId.set(state.bus, state);
  }
  return BUS_ORDER.map((id) => {
    const meta = BUS_META[id];
    const synced = byId.get(id);
    return {
      id,
      label: meta.label,
      gainDb: synced ? synced.gain_db : meta.defaultGainDb,
      muted: synced ? synced.muted : meta.defaultMuted,
      solo: false,
      accent: meta.accent,
      peakDbL: -60,
      peakDbR: -60,
      channels: meta.channels,
    };
  });
}

// Isolated with React.memo so 20 Hz VuLevels telemetry never re-renders the pad grid
export const StudioMixer = memo(function StudioMixer({
  busStates,
  autoDuckingEnabled,
  duckingAttenuationDb,
  initialDuckingActive,
  rnnoiseEnabled,
  isError,
  previewMode = null,
  demoActiveVoicesCount = 0,
  registerVuHandler,
  onSetBusGain,
  onToggleAutoDucking,
  onToggleRnnoise,
  onCloseDrawer,
}: StudioMixerProps) {
  const [faders, setFaders] = useState<BusFaderState[]>(() => buildInitialFaders(busStates));
  const [duckingActive, setDuckingActive] = useState(initialDuckingActive);
  const fadersRef = useRef(faders);
  fadersRef.current = faders;

  // Sync gains & mutes when StateSync arrives (preserving current meter peaks)
  useEffect(() => {
    if (busStates.length === 0) return;
    const byId = new Map<BusId, BusGainState>();
    for (const s of busStates) {
      byId.set(s.bus, s);
    }
    setFaders((prev) =>
      prev.map((fader) => {
        const next = byId.get(fader.id);
        if (!next) return fader;
        return {
          ...fader,
          gainDb: next.gain_db,
          muted: next.muted,
        };
      }),
    );
  }, [busStates]);

  useEffect(() => {
    setDuckingActive(initialDuckingActive);
  }, [initialDuckingActive]);

  // Live 20 Hz VuLevels subscription isolated inside StudioMixer
  useEffect(() => {
    return registerVuHandler((event) => {
      const levels = new Map<BusId, BusVuLevel>();
      for (const busLevel of event.buses) {
        levels.set(busLevel.bus, busLevel);
      }
      setDuckingActive(event.ducking_active);
      setFaders((prev) =>
        prev.map((fader) => {
          if (isError || fader.muted) {
            return fader.peakDbL === -60 && fader.peakDbR === -60
              ? fader
              : { ...fader, peakDbL: -60, peakDbR: -60 };
          }
          const level = levels.get(fader.id);
          if (!level) return fader;
          return {
            ...fader,
            peakDbL: level.peak_db_l,
            peakDbR: level.peak_db_r,
          };
        }),
      );
    });
  }, [isError, registerVuHandler]);

  // Preview-only simulated 20 Hz meters (lazy-imported only when ?preview= is active)
  useEffect(() => {
    if (!previewMode) return;
    let cancelled = false;
    let intervalId: number | null = null;
    let tick = 0;

    void import('../mocks/deckFixtures').then(({ stepDemoMeterFrame }) => {
      if (cancelled) return;
      intervalId = window.setInterval(() => {
        tick += 1;
        setFaders((prev) =>
          stepDemoMeterFrame(prev, demoActiveVoicesCount, isError, tick),
        );
      }, 50);
    });

    return () => {
      cancelled = true;
      if (intervalId !== null) window.clearInterval(intervalId);
    };
  }, [demoActiveVoicesCount, isError, previewMode]);

  const handleChangeFader = useCallback(
    (id: string, nextDb: number) => {
      const bus = id as BusId;
      const current = fadersRef.current.find((f) => f.id === bus);
      const muted = current?.muted ?? false;
      setFaders((prev) =>
        prev.map((f) => (f.id === bus ? { ...f, gainDb: nextDb } : f)),
      );
      onSetBusGain(bus, nextDb, muted);
    },
    [onSetBusGain],
  );

  const handleToggleMute = useCallback(
    (id: string) => {
      const bus = id as BusId;
      const current = fadersRef.current.find((f) => f.id === bus);
      if (!current) return;
      const nextMuted = !current.muted;
      setFaders((prev) =>
        prev.map((f) =>
          f.id === bus
            ? {
                ...f,
                muted: nextMuted,
                peakDbL: nextMuted ? -60 : f.peakDbL,
                peakDbR: nextMuted ? -60 : f.peakDbR,
              }
            : f,
        ),
      );
      onSetBusGain(bus, current.gainDb, nextMuted);
    },
    [onSetBusGain],
  );

  const handleToggleSolo = useCallback((id: string) => {
    setFaders((prev) =>
      prev.map((f) => (f.id === id ? { ...f, solo: !f.solo } : f)),
    );
  }, []);

  const attenuationLabel = `${Math.round(duckingAttenuationDb)} dB`;

  return (
    <aside className={styles.mixerColumn} aria-label="4-bus audio mixer console">
      <div className={styles.mixerHeader}>
        <div className={styles.titleGroup}>
          <h2 className={styles.mixerTitle}>Studio Mixer</h2>
          {duckingActive && autoDuckingEnabled ? (
            <span className={styles.duckActiveBadge} role="status">
              DUCKING
            </span>
          ) : null}
        </div>

        <div className={styles.dspToggles}>
          <button
            type="button"
            className={`${styles.dspToggle} ${rnnoiseEnabled ? styles.rnnoiseActive : ''}`}
            aria-pressed={rnnoiseEnabled}
            onClick={onToggleRnnoise}
          >
            RNNoise: {rnnoiseEnabled ? 'ON' : 'OFF'}
          </button>

          <button
            type="button"
            className={`${styles.dspToggle} ${autoDuckingEnabled ? styles.duckingActive : ''}`}
            aria-pressed={autoDuckingEnabled}
            onClick={onToggleAutoDucking}
          >
            Duck <span className={styles.monoNum}>{attenuationLabel}</span>:{' '}
            {autoDuckingEnabled ? 'ON' : 'OFF'}
          </button>

          {onCloseDrawer ? (
            <button
              type="button"
              className={styles.drawerCloseBtn}
              aria-label="Close Studio Mixer drawer"
              onClick={onCloseDrawer}
            >
              Close
            </button>
          ) : null}
        </div>
      </div>

      <div className={styles.faderBank}>
        {faders.map((fader) => {
          const isDuckedBus =
            duckingActive &&
            autoDuckingEnabled &&
            (fader.id === 'ambience' || fader.id === 'sfx');
          return (
            <FaderSlider
              key={fader.id}
              id={fader.id}
              label={fader.label}
              gainDb={fader.gainDb}
              muted={fader.muted}
              solo={fader.solo}
              accent={fader.accent}
              duckOffsetDb={isDuckedBus ? duckingAttenuationDb : 0}
              peakDbL={isError ? -60 : fader.peakDbL}
              peakDbR={isError ? -60 : fader.peakDbR}
              channels={fader.channels}
              onChangeGainDb={handleChangeFader}
              onToggleMute={handleToggleMute}
              onToggleSolo={handleToggleSolo}
            />
          );
        })}
      </div>

      <div className={styles.safetyStrip}>
        <span className={styles.safetyText}>Bus 1 Sidetone Muted</span>
        <span className={styles.safetyLimiter}>
          Limiter <span className={styles.monoNum}>-1.0 dBTP</span>
        </span>
      </div>
    </aside>
  );
});
