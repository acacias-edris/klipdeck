import { useEffect, useRef } from 'react';

export interface MeterBallisticsState {
  levelDb: number;
  peakHoldDb: number;
  peakHoldUntilMs: number;
  lastStepMs: number;
}

export interface MeterBallisticsConfig {
  minDb?: number;
  maxDb?: number;
  releaseMs?: number;
  peakHoldMs?: number;
}

export const DEFAULT_METER_MIN_DB = -60;
export const DEFAULT_METER_MAX_DB = 0;
export const DEFAULT_METER_RELEASE_MS = 300;
export const DEFAULT_METER_PEAK_HOLD_MS = 1000;

export function stepMeterBallistics(
  prev: MeterBallisticsState,
  targetDb: number,
  nowMs: number,
  config: MeterBallisticsConfig = {},
): MeterBallisticsState {
  const minDb = config.minDb ?? DEFAULT_METER_MIN_DB;
  const maxDb = config.maxDb ?? DEFAULT_METER_MAX_DB;
  const releaseMs = config.releaseMs ?? DEFAULT_METER_RELEASE_MS;
  const peakHoldMs = config.peakHoldMs ?? DEFAULT_METER_PEAK_HOLD_MS;

  const clampedTarget = Math.max(minDb, Math.min(maxDb, targetDb));
  const dtMs = Math.max(0, nowMs - prev.lastStepMs);
  const fullSpanDb = Math.max(1, maxDb - minDb);
  const decayPerMs = fullSpanDb / Math.max(1, releaseMs);

  let nextLevelDb: number;
  if (clampedTarget >= prev.levelDb) {
    nextLevelDb = clampedTarget;
  } else {
    nextLevelDb = Math.max(clampedTarget, prev.levelDb - decayPerMs * dtMs);
  }

  let nextPeakHoldDb = prev.peakHoldDb;
  let nextPeakHoldUntilMs = prev.peakHoldUntilMs;

  if (nextLevelDb >= prev.peakHoldDb) {
    nextPeakHoldDb = nextLevelDb;
    nextPeakHoldUntilMs = nowMs + peakHoldMs;
  } else if (nowMs >= prev.peakHoldUntilMs) {
    const peakDecayMs = Math.max(0, nowMs - Math.max(prev.lastStepMs, prev.peakHoldUntilMs));
    nextPeakHoldDb = Math.max(nextLevelDb, prev.peakHoldDb - decayPerMs * peakDecayMs);
  }

  return {
    levelDb: nextLevelDb,
    peakHoldDb: nextPeakHoldDb,
    peakHoldUntilMs: nextPeakHoldUntilMs,
    lastStepMs: nowMs,
  };
}

export interface UseMeterBallisticsOptions {
  targetDbL: number;
  targetDbR: number;
  channels: 1 | 2;
  thresholdsDb: readonly number[];
  prefersReducedMotion: boolean;
  showUnit?: boolean;
  releaseMs?: number;
  peakHoldMs?: number;
}

function formatPeakLabel(db: number, showUnit: boolean): string {
  if (db <= DEFAULT_METER_MIN_DB) return showUnit ? '-∞ dB' : '-∞';
  const prefix = db > 0 ? '+' : '';
  return showUnit ? `${prefix}${db.toFixed(1)} dB` : `${prefix}${db.toFixed(1)}`;
}

export function useMeterBallistics({
  targetDbL,
  targetDbR,
  channels,
  thresholdsDb,
  prefersReducedMotion,
  showUnit = true,
  releaseMs = DEFAULT_METER_RELEASE_MS,
  peakHoldMs = DEFAULT_METER_PEAK_HOLD_MS,
}: UseMeterBallisticsOptions) {
  const leftSegmentsRef = useRef<(HTMLSpanElement | null)[]>([]);
  const rightSegmentsRef = useRef<(HTMLSpanElement | null)[]>([]);
  const readoutRef = useRef<HTMLSpanElement | null>(null);
  const clipBadgeRef = useRef<HTMLSpanElement | null>(null);

  const targetsRef = useRef({ targetDbL, targetDbR });
  targetsRef.current = { targetDbL, targetDbR };

  const stateLRef = useRef<MeterBallisticsState>({
    levelDb: targetDbL,
    peakHoldDb: targetDbL,
    peakHoldUntilMs: 0,
    lastStepMs: typeof performance !== 'undefined' ? performance.now() : 0,
  });

  const stateRRef = useRef<MeterBallisticsState>({
    levelDb: targetDbR,
    peakHoldDb: targetDbR,
    peakHoldUntilMs: 0,
    lastStepMs: typeof performance !== 'undefined' ? performance.now() : 0,
  });

  const paintChannel = useRef(
    (els: (HTMLSpanElement | null)[], levelDb: number, peakHoldDb: number) => {
      let peakIndex = -1;
      for (let i = 0; i < thresholdsDb.length; i += 1) {
        if (peakHoldDb >= thresholdsDb[i]) {
          peakIndex = i;
        }
      }
      for (let i = 0; i < thresholdsDb.length; i += 1) {
        const el = els[i];
        if (!el) continue;
        const lit = levelDb >= thresholdsDb[i];
        const isPeakMarker = i === peakIndex && peakHoldDb > DEFAULT_METER_MIN_DB;
        el.style.opacity = lit || isPeakMarker ? '1' : '0.18';
      }
    },
  );

  // Instant 20 Hz updates when reduced motion is enabled
  useEffect(() => {
    if (!prefersReducedMotion) return;
    const now = typeof performance !== 'undefined' ? performance.now() : 0;
    stateLRef.current = {
      levelDb: targetDbL,
      peakHoldDb: targetDbL,
      peakHoldUntilMs: now,
      lastStepMs: now,
    };
    stateRRef.current = {
      levelDb: targetDbR,
      peakHoldDb: targetDbR,
      peakHoldUntilMs: now,
      lastStepMs: now,
    };

    paintChannel.current(leftSegmentsRef.current, targetDbL, targetDbL);
    if (channels === 2) {
      paintChannel.current(rightSegmentsRef.current, targetDbR, targetDbR);
    }
    const maxPeak = channels === 2 ? Math.max(targetDbL, targetDbR) : targetDbL;
    if (readoutRef.current) {
      readoutRef.current.textContent = formatPeakLabel(maxPeak, showUnit);
    }
    if (clipBadgeRef.current) {
      clipBadgeRef.current.style.opacity = maxPeak > -1 ? '1' : '0';
    }
  }, [channels, prefersReducedMotion, showUnit, targetDbL, targetDbR, thresholdsDb]);

  // Smooth display-refresh-rate rAF interpolation between 20 Hz frames
  useEffect(() => {
    if (prefersReducedMotion) return;

    let rafId = 0;
    let active = true;

    const frame = (nowMs: number) => {
      if (!active) return;

      const { targetDbL: curL, targetDbR: curR } = targetsRef.current;
      stateLRef.current = stepMeterBallistics(stateLRef.current, curL, nowMs, {
        releaseMs,
        peakHoldMs,
      });
      stateRRef.current = stepMeterBallistics(stateRRef.current, curR, nowMs, {
        releaseMs,
        peakHoldMs,
      });

      paintChannel.current(
        leftSegmentsRef.current,
        stateLRef.current.levelDb,
        stateLRef.current.peakHoldDb,
      );
      if (channels === 2) {
        paintChannel.current(
          rightSegmentsRef.current,
          stateRRef.current.levelDb,
          stateRRef.current.peakHoldDb,
        );
      }

      const maxPeak =
        channels === 2
          ? Math.max(stateLRef.current.peakHoldDb, stateRRef.current.peakHoldDb)
          : stateLRef.current.peakHoldDb;

      if (readoutRef.current) {
        readoutRef.current.textContent = formatPeakLabel(maxPeak, showUnit);
      }
      if (clipBadgeRef.current) {
        clipBadgeRef.current.style.opacity = maxPeak > -1 ? '1' : '0';
      }

      rafId = requestAnimationFrame(frame);
    };

    rafId = requestAnimationFrame(frame);

    return () => {
      active = false;
      cancelAnimationFrame(rafId);
    };
  }, [channels, peakHoldMs, prefersReducedMotion, releaseMs, showUnit, thresholdsDb]);

  return {
    leftSegmentsRef,
    rightSegmentsRef,
    readoutRef,
    clipBadgeRef,
  };
}
