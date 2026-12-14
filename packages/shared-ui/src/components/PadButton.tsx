import { memo, useCallback, useEffect, useRef } from 'react';
import { usePlayhead } from '../hooks/usePlayhead';
import { usePrefersReducedMotion } from '../hooks/usePrefersReducedMotion';
import { PLAY_MODE_LABELS, type PadCategory, type PlayMode } from '../types/ui';
import { formatShortcutBadge } from '../utils/hotkeyUtils';
import styles from './PadButton.module.css';

export interface PadButtonProps {
  id: string;
  title: string;
  mode: PlayMode;
  bus?: 'sfx' | 'ambience';
  category?: PadCategory;
  lufs: number;
  lufsGainDb?: number;
  durationSec: number;
  peaks?: number[];
  hotkey?: string;
  hotkeyDimmed?: boolean;
  chokeGroup?: string;
  isPlaying?: boolean;
  progress?: number;
  startedAtMs?: number;
  triggerNonce?: number;
  panicFading?: boolean;
  compact?: boolean;
  oledDim?: boolean;
  disableAnimationsOnOledDim?: boolean;
  fullWidthMobile?: boolean;
  onTrigger?: (id: string) => void;
  onRelease?: (id: string) => void;
  onPlaybackComplete?: (id: string) => void;
}

const DEFAULT_PEAKS = [
  0.22, 0.45, 0.72, 0.58, 0.88, 0.94, 0.65, 0.48, 0.76, 0.52, 0.34, 0.62, 0.78, 0.44, 0.3, 0.54,
  0.38, 0.24, 0.18, 0.14,
];

const RING_RADIUS = 9;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

function formatDuration(seconds: number): string {
  if (seconds >= 60) {
    const mins = Math.floor(seconds / 60);
    const secs = Math.floor(seconds % 60);
    return `${mins}:${secs.toString().padStart(2, '0')}`;
  }
  return `${seconds.toFixed(1)}s`;
}

export const PadButton = memo(function PadButton({
  id,
  title,
  mode,
  bus = 'sfx',
  category = bus === 'ambience' ? 'ambience' : 'reaction',
  lufs,
  lufsGainDb = 0,
  durationSec,
  peaks = DEFAULT_PEAKS,
  hotkey,
  hotkeyDimmed = false,
  chokeGroup,
  isPlaying = false,
  progress = 0,
  startedAtMs,
  triggerNonce = 0,
  panicFading = false,
  compact = false,
  oledDim = false,
  disableAnimationsOnOledDim = false,
  fullWidthMobile = false,
  onTrigger,
  onRelease,
  onPlaybackComplete,
}: PadButtonProps) {
  const holdActiveRef = useRef(false);
  const prefersReducedMotion = usePrefersReducedMotion();
  const isAmbience = bus === 'ambience';
  const suppressOledEffects = oledDim && disableAnimationsOnOledDim;
  const isUnmeasuredLufs = !Number.isFinite(lufs) || lufs <= -69.5;
  const compensatedLufs =
    !isUnmeasuredLufs && Number.isFinite(lufsGainDb) ? lufs + lufsGainDb : lufs;
  const lufsTelemetryLabel = isUnmeasuredLufs
    ? 'LUFS N/A'
    : Math.abs(compensatedLufs + 14.0) > 0.5
      ? `${compensatedLufs.toFixed(1)} LUFS`
      : null;
  const bars = compact ? peaks.slice(0, 16) : peaks;

  const handleComplete = useCallback(() => {
    onPlaybackComplete?.(id);
  }, [id, onPlaybackComplete]);

  const { ringCircleRef, playheadTrackRef } = usePlayhead({
    isPlaying,
    durationSec,
    startedAtMs,
    initialProgress: progress,
    loop: mode === 'Loop',
    triggerNonce,
    ringCircumference: RING_CIRCUMFERENCE,
    disablePlayheadMotion: suppressOledEffects,
    onComplete: mode === 'Loop' ? undefined : handleComplete,
  });

  // Track last seen triggerNonce so flash replays cleanly on RESTART without forced reflow
  const lastNonceRef = useRef(triggerNonce);
  const shouldFlash = isPlaying && triggerNonce > 0 && !prefersReducedMotion && !suppressOledEffects;
  const hitFlashClass = shouldFlash
    ? triggerNonce % 2 === 1
      ? styles.hitFlashOdd
      : styles.hitFlashEven
    : '';

  useEffect(() => {
    lastNonceRef.current = triggerNonce;
  }, [triggerNonce]);

  const handlePointerDown = useCallback(() => {
    if (mode === 'Hold') {
      holdActiveRef.current = true;
      onTrigger?.(id);
    }
  }, [id, mode, onTrigger]);

  const handlePointerUp = useCallback(() => {
    if (mode === 'Hold' && holdActiveRef.current) {
      holdActiveRef.current = false;
      onRelease?.(id);
    }
  }, [id, mode, onRelease]);

  const handleClick = useCallback(() => {
    if (mode !== 'Hold') {
      onTrigger?.(id);
    }
  }, [id, mode, onTrigger]);

  const handleKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (mode === 'Hold' && (event.key === ' ' || event.key === 'Enter') && !event.repeat) {
        holdActiveRef.current = true;
        onTrigger?.(id);
      }
    },
    [id, mode, onTrigger],
  );

  const handleKeyUp = useCallback(
    (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (mode === 'Hold' && (event.key === ' ' || event.key === 'Enter') && holdActiveRef.current) {
        holdActiveRef.current = false;
        onRelease?.(id);
      }
    },
    [id, mode, onRelease],
  );

  const categoryClass = styles[`cat_${category}`] ?? '';

  const classNames = [
    styles.pad,
    categoryClass,
    compact ? styles.compact : '',
    fullWidthMobile ? styles.fullWidthMobile : '',
    isPlaying ? styles.playing : '',
    panicFading ? styles.panicFading : '',
    isAmbience ? styles.ambience : '',
    oledDim ? styles.oledDim : '',
    hitFlashClass,
  ]
    .filter(Boolean)
    .join(' ');

  const initialDashOffset = RING_CIRCUMFERENCE * (1 - Math.max(0, Math.min(1, progress)));

  return (
    <button
      type="button"
      className={classNames}
      aria-pressed={isPlaying}
      aria-label={`${title}, ${PLAY_MODE_LABELS[mode]}, ${formatDuration(durationSec)}`}
      data-playing={isPlaying ? 'true' : 'false'}
      data-hit-flash={shouldFlash ? (triggerNonce % 2 === 1 ? 'odd' : 'even') : 'none'}
      onClick={handleClick}
      onPointerDown={handlePointerDown}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerUp}
      onPointerLeave={handlePointerUp}
      onKeyDown={handleKeyDown}
      onKeyUp={handleKeyUp}
    >
      <span
        className={`${styles.activeGlowLayer} ${isAmbience ? styles.activeGlowAmbience : ''}`}
        aria-hidden="true"
      />

      <div className={styles.topRow}>
        <span className={`${styles.modePill} ${isAmbience ? styles.modePillAmbience : ''}`}>
          {PLAY_MODE_LABELS[mode]}
        </span>

        <div className={styles.statusCluster}>
          {hotkey && !compact ? (
            <span
              className={`${styles.hotkey} ${hotkeyDimmed ? styles.hotkeyDimmed : ''}`}
              data-hotkey-dimmed={hotkeyDimmed ? 'true' : 'false'}
              title={
                hotkeyDimmed
                  ? `${formatShortcutBadge(hotkey)} (Global shortcuts paused)`
                  : formatShortcutBadge(hotkey)
              }
            >
              {formatShortcutBadge(hotkey)}
            </span>
          ) : null}
          {isPlaying ? (
            <svg
              className={styles.ringSvg}
              width="22"
              height="22"
              viewBox="0 0 22 22"
              aria-hidden="true"
            >
              <circle
                className={styles.ringTrack}
                cx="11"
                cy="11"
                r={RING_RADIUS}
                strokeWidth="2.5"
                fill="none"
              />
              <circle
                ref={ringCircleRef}
                className={isAmbience ? styles.ringProgressAmbience : styles.ringProgress}
                cx="11"
                cy="11"
                r={RING_RADIUS}
                strokeWidth="2.5"
                fill="none"
                strokeDasharray={RING_CIRCUMFERENCE}
                strokeDashoffset={initialDashOffset}
                strokeLinecap="round"
                transform="rotate(-90 11 11)"
              />
            </svg>
          ) : null}
        </div>
      </div>

      <span className={styles.title}>{title}</span>

      <div className={styles.waveformLayer} aria-hidden="true">
        {bars.map((peak, index) => {
          const normalized = Math.max(0.14, Math.min(1, peak));
          return (
            <span
              key={index}
              className={styles.waveBar}
              style={{ height: `${Math.round(normalized * 100)}%` }}
            />
          );
        })}
        {isPlaying && !suppressOledEffects ? (
          <span ref={playheadTrackRef} className={styles.playheadTrack}>
            <span className={`${styles.playhead} ${isAmbience ? styles.playheadAmbience : ''}`} />
          </span>
        ) : null}
      </div>

      <div className={styles.bottomRow}>
        <span className={styles.categoryLabel}>
          {lufsTelemetryLabel ? (
            <span className={styles.lufsTelemetry}>{lufsTelemetryLabel}</span>
          ) : chokeGroup && !compact ? (
            chokeGroup
          ) : (
            ''
          )}
        </span>
        <span className={styles.durationTelemetry}>{formatDuration(durationSec)}</span>
      </div>
    </button>
  );
});
