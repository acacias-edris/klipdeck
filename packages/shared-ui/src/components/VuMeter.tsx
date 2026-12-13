import { memo } from 'react';
import { useMeterBallistics } from '../hooks/useMeterBallistics';
import { usePrefersReducedMotion } from '../hooks/usePrefersReducedMotion';
import styles from './VuMeter.module.css';

export interface VuMeterProps {
  label?: string;
  peakDbL: number;
  peakDbR?: number;
  channels?: 1 | 2;
  orientation?: 'horizontal' | 'vertical';
}

const HORIZONTAL_THRESHOLDS_DB = [-48, -42, -36, -30, -24, -18, -12, -9, -6, -4.5, -3, -1.5, -1, -0.2];
const VERTICAL_THRESHOLDS_DB = [...HORIZONTAL_THRESHOLDS_DB].reverse();

function getSegmentZone(thresholdDb: number): 'safe' | 'warn' | 'clip' {
  if (thresholdDb > -1) return 'clip';
  if (thresholdDb >= -6) return 'warn';
  return 'safe';
}

function formatPeakDb(db: number): string {
  if (db <= -60) return '-∞ dB';
  const prefix = db > 0 ? '+' : '';
  return `${prefix}${db.toFixed(1)} dB`;
}

export const VuMeter = memo(function VuMeter({
  label = 'Level',
  peakDbL,
  peakDbR,
  channels = 2,
  orientation = 'horizontal',
}: VuMeterProps) {
  const rightDb = peakDbR ?? peakDbL;
  const maxPeak = channels === 2 ? Math.max(peakDbL, rightDb) : peakDbL;
  const isClipping = maxPeak > -1;
  const prefersReducedMotion = usePrefersReducedMotion();
  const thresholds =
    orientation === 'vertical' ? VERTICAL_THRESHOLDS_DB : HORIZONTAL_THRESHOLDS_DB;

  const { leftSegmentsRef, rightSegmentsRef, readoutRef, clipBadgeRef } = useMeterBallistics({
    targetDbL: peakDbL,
    targetDbR: rightDb,
    channels,
    thresholdsDb: thresholds,
    prefersReducedMotion,
    showUnit: orientation !== 'vertical',
  });

  const peakText = formatPeakDb(maxPeak);

  if (orientation === 'vertical') {
    const columnIndexes = channels === 2 ? [0, 1] : [0];
    return (
      <div
        className={styles.verticalMeter}
        role="meter"
        aria-label={`${label} level`}
        aria-valuemin={-60}
        aria-valuemax={0}
        aria-valuenow={Math.max(-60, Math.min(0, maxPeak))}
        aria-valuetext={peakText}
      >
        <div className={styles.verticalColumns}>
          {columnIndexes.map((colIdx) => (
            <div key={colIdx} className={styles.verticalCol}>
              {VERTICAL_THRESHOLDS_DB.map((threshold, segIdx) => {
                const zone = getSegmentZone(threshold);
                const zoneClass =
                  zone === 'clip'
                    ? styles.segClip
                    : zone === 'warn'
                      ? styles.segWarn
                      : styles.segSafe;
                const lit = (colIdx === 0 ? peakDbL : rightDb) >= threshold;
                return (
                  <span
                    key={threshold}
                    ref={(el) => {
                      if (colIdx === 0) leftSegmentsRef.current[segIdx] = el;
                      else rightSegmentsRef.current[segIdx] = el;
                    }}
                    className={`${styles.vSegment} ${zoneClass}`}
                    style={{ opacity: lit ? 1 : 0.18 }}
                  />
                );
              })}
            </div>
          ))}
        </div>
        <span
          ref={readoutRef}
          className={`${styles.vPeakReadout} ${isClipping ? styles.peakClip : ''}`}
        >
          {maxPeak <= -60 ? '-∞' : maxPeak.toFixed(1)}
        </span>
      </div>
    );
  }

  const rowIndexes = channels === 2 ? [0, 1] : [0];

  return (
    <div
      className={styles.meter}
      role="meter"
      aria-label={`${label} level`}
      aria-valuemin={-60}
      aria-valuemax={0}
      aria-valuenow={Math.max(-60, Math.min(0, maxPeak))}
      aria-valuetext={peakText}
    >
      <div className={styles.header}>
        <span className={styles.label}>{label}</span>
        <div className={styles.readoutRow}>
          <span
            ref={clipBadgeRef}
            className={styles.clipBadge}
            style={{ opacity: isClipping ? 1 : 0 }}
          >
            CLIP
          </span>
          <span
            ref={readoutRef}
            className={`${styles.peakDb} ${isClipping ? styles.peakClip : ''}`}
          >
            {peakText}
          </span>
        </div>
      </div>

      <div className={styles.channels}>
        {rowIndexes.map((rowIdx) => (
          <div key={rowIdx} className={styles.segmentRow}>
            <span className={styles.channelTag}>
              {channels === 1 ? 'M' : rowIdx === 0 ? 'L' : 'R'}
            </span>
            <div className={styles.segments}>
              {HORIZONTAL_THRESHOLDS_DB.map((threshold, segIdx) => {
                const zone = getSegmentZone(threshold);
                const zoneClass =
                  zone === 'clip'
                    ? styles.segClip
                    : zone === 'warn'
                      ? styles.segWarn
                      : styles.segSafe;
                const lit = (rowIdx === 0 ? peakDbL : rightDb) >= threshold;
                return (
                  <span
                    key={threshold}
                    ref={(el) => {
                      if (rowIdx === 0) leftSegmentsRef.current[segIdx] = el;
                      else rightSegmentsRef.current[segIdx] = el;
                    }}
                    className={`${styles.segment} ${zoneClass}`}
                    style={{ opacity: lit ? 1 : 0.18 }}
                  />
                );
              })}
            </div>
          </div>
        ))}
      </div>
    </div>
  );
});
