import { memo, useCallback, useRef } from 'react';
import { VuMeter } from './VuMeter';
import styles from './FaderSlider.module.css';

export interface FaderSliderProps {
  id: string;
  label: string;
  gainDb: number;
  minDb?: number;
  maxDb?: number;
  muted: boolean;
  solo?: boolean;
  showSolo?: boolean;
  accent?: 'primary' | 'ambience' | 'success' | 'neutral' | 'mic' | 'sfx' | 'monitor';
  compact?: boolean;
  duckOffsetDb?: number;
  peakDbL?: number;
  peakDbR?: number;
  channels?: 1 | 2;
  onChangeGainDb?: (id: string, nextDb: number) => void;
  onToggleMute?: (id: string) => void;
  onToggleSolo?: (id: string) => void;
}

const SCALE_TICKS_DB = [0, -6, -12, -24];

function formatDb(db: number, muted: boolean, minDb: number): string {
  if (muted || db <= minDb) {
    return '-∞ dB';
  }
  const rounded = Math.abs(db) < 0.05 ? 0 : db;
  const prefix = rounded > 0 ? '+' : '';
  return `${prefix}${rounded.toFixed(1)} dB`;
}

export const FaderSlider = memo(function FaderSlider({
  id,
  label,
  gainDb,
  minDb = -60,
  maxDb = 6,
  muted,
  solo = false,
  showSolo = true,
  accent = 'primary',
  compact = false,
  duckOffsetDb = 0,
  peakDbL,
  peakDbR,
  channels = 2,
  onChangeGainDb,
  onToggleMute,
  onToggleSolo,
}: FaderSliderProps) {
  const trackRef = useRef<HTMLDivElement>(null);
  const activePointerIdRef = useRef<number | null>(null);
  const clampedDb = Math.max(minDb, Math.min(maxDb, gainDb));
  const effectiveDb = Math.max(minDb, Math.min(maxDb, clampedDb + duckOffsetDb));
  const ratio = (clampedDb - minDb) / (maxDb - minDb);
  const effectiveRatio = (effectiveDb - minDb) / (maxDb - minDb);
  const percent = Math.max(0, Math.min(100, ratio * 100));
  const duckSlidePct = Math.max(0, (ratio - effectiveRatio) * 100);
  const formattedValue = formatDb(clampedDb, muted, minDb);

  const updateFromClientY = useCallback(
    (clientY: number) => {
      const track = trackRef.current;
      if (!track) return;
      const rect = track.getBoundingClientRect();
      if (rect.height <= 0) return;
      const normalized = 1 - (clientY - rect.top) / rect.height;
      const clampedRatio = Math.max(0, Math.min(1, normalized));
      const nextDb = Math.round((minDb + clampedRatio * (maxDb - minDb)) * 2) / 2;
      onChangeGainDb?.(id, nextDb);
    },
    [id, maxDb, minDb, onChangeGainDb],
  );

  const handlePointerDown = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      if (activePointerIdRef.current !== null) return;
      activePointerIdRef.current = event.pointerId;
      event.currentTarget.setPointerCapture(event.pointerId);
      updateFromClientY(event.clientY);
    },
    [updateFromClientY],
  );

  const handlePointerMove = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      if (activePointerIdRef.current !== event.pointerId) return;
      if (event.buttons === 0 && event.pointerType === 'mouse') return;
      updateFromClientY(event.clientY);
    },
    [updateFromClientY],
  );

  const handlePointerEnd = useCallback((event: React.PointerEvent<HTMLDivElement>) => {
    if (activePointerIdRef.current !== event.pointerId) return;
    activePointerIdRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  }, []);

  const handleKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>) => {
      let delta = 0;
      if (event.key === 'ArrowUp' || event.key === 'ArrowRight') delta = 1;
      else if (event.key === 'ArrowDown' || event.key === 'ArrowLeft') delta = -1;
      else if (event.key === 'PageUp') delta = 6;
      else if (event.key === 'PageDown') delta = -6;
      else if (event.key === 'Home') {
        event.preventDefault();
        onChangeGainDb?.(id, minDb);
        return;
      } else if (event.key === 'End') {
        event.preventDefault();
        onChangeGainDb?.(id, maxDb);
        return;
      } else if (event.key === '0') {
        event.preventDefault();
        onChangeGainDb?.(id, 0);
        return;
      }
      if (delta !== 0) {
        event.preventDefault();
        const nextDb = Math.max(minDb, Math.min(maxDb, clampedDb + delta));
        onChangeGainDb?.(id, nextDb);
      }
    },
    [clampedDb, id, maxDb, minDb, onChangeGainDb],
  );

  const fillClass = muted
    ? styles.fillMuted
    : accent === 'mic' || accent === 'success' || (accent === 'primary' && id === 'mic')
      ? styles.fillMic
      : accent === 'ambience'
        ? styles.fillAmbience
        : accent === 'monitor' || accent === 'neutral'
          ? styles.fillMonitor
          : styles.fillSfx;

  return (
    <div className={`${styles.strip} ${compact ? styles.compact : ''}`}>
      <span className={styles.label}>{label}</span>
      <span className={`${styles.readout} ${muted ? styles.readoutMuted : ''}`}>
        {formattedValue}
      </span>

      <div className={styles.faderMeterRow}>
        <div className={styles.scaleColumn} aria-hidden="true">
          {SCALE_TICKS_DB.map((tick) => {
            const bottomPct = ((tick - minDb) / (maxDb - minDb)) * 100;
            return (
              <span key={tick} className={styles.scaleTick} style={{ bottom: `${bottomPct}%` }}>
                {tick}
              </span>
            );
          })}
        </div>

        <div
          ref={trackRef}
          role="slider"
          tabIndex={0}
          aria-label={`${label} gain fader`}
          aria-orientation="vertical"
          aria-valuemin={minDb}
          aria-valuemax={maxDb}
          aria-valuenow={clampedDb}
          aria-valuetext={formattedValue}
          className={styles.trackArea}
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={handlePointerEnd}
          onPointerCancel={handlePointerEnd}
          onKeyDown={handleKeyDown}
        >
          <div className={styles.trackRail}>
            {SCALE_TICKS_DB.map((tick) => {
              const bottomPct = ((tick - minDb) / (maxDb - minDb)) * 100;
              return (
                <span
                  key={tick}
                  className={`${styles.railNotch} ${tick === 0 ? styles.railNotchZero : ''}`}
                  style={{ bottom: `${bottomPct}%` }}
                  aria-hidden="true"
                />
              );
            })}
            <div className={`${styles.trackFill} ${fillClass}`} style={{ height: `${percent}%` }} />
            <div
              className={styles.thumbSlideWrap}
              style={{ transform: `translateY(${duckSlidePct}%)` }}
            >
              <div className={styles.thumb} style={{ bottom: `${percent}%` }}>
                <span className={styles.thumbGrip} aria-hidden="true" />
              </div>
            </div>
          </div>
        </div>

        {peakDbL !== undefined ? (
          <div className={styles.inlineMeter}>
            <VuMeter
              label={label}
              peakDbL={peakDbL}
              peakDbR={peakDbR}
              channels={channels}
              orientation="vertical"
            />
          </div>
        ) : null}
      </div>

      <div className={styles.actions}>
        <button
          type="button"
          className={`${styles.toggleBtn} ${muted ? styles.muteActive : ''}`}
          aria-pressed={muted}
          aria-label={`${muted ? 'Unmute' : 'Mute'} ${label}`}
          data-muted={muted ? 'true' : 'false'}
          onPointerDown={(event) => event.stopPropagation()}
          onClick={() => onToggleMute?.(id)}
        >
          MUTE
        </button>
        {showSolo ? (
          <button
            type="button"
            className={`${styles.toggleBtn} ${solo ? styles.soloActive : ''}`}
            aria-pressed={solo}
            aria-label={`${solo ? 'Disable solo' : 'Solo'} ${label}`}
            onPointerDown={(event) => event.stopPropagation()}
            onClick={() => onToggleSolo?.(id)}
          >
            SOLO
          </button>
        ) : null}
      </div>
    </div>
  );
});
