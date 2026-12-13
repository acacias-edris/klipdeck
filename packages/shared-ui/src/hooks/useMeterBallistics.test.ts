import { describe, expect, it } from 'vitest';
import {
  DEFAULT_METER_PEAK_HOLD_MS,
  DEFAULT_METER_RELEASE_MS,
  stepMeterBallistics,
  type MeterBallisticsState,
} from './useMeterBallistics';

describe('useMeterBallistics (stepMeterBallistics)', () => {
  it('applies instant attack when target exceeds current level', () => {
    const initial: MeterBallisticsState = {
      levelDb: -40,
      peakHoldDb: -40,
      peakHoldUntilMs: 0,
      lastStepMs: 100,
    };

    const next = stepMeterBallistics(initial, -3, 116);
    expect(next.levelDb).toBe(-3);
    expect(next.peakHoldDb).toBe(-3);
    expect(next.peakHoldUntilMs).toBe(116 + DEFAULT_METER_PEAK_HOLD_MS);
  });

  it('decays across 300ms release window and holds peak for 1000ms before releasing', () => {
    // Full 60 dB span over 300ms = 0.2 dB/ms
    const initial: MeterBallisticsState = {
      levelDb: 0,
      peakHoldDb: 0,
      peakHoldUntilMs: 1000,
      lastStepMs: 0,
    };

    // After 150ms: level drops 30 dB (-30 dB), peak hold stays at 0 dB
    const mid = stepMeterBallistics(initial, -60, 150, {
      releaseMs: DEFAULT_METER_RELEASE_MS,
      peakHoldMs: DEFAULT_METER_PEAK_HOLD_MS,
    });
    expect(mid.levelDb).toBeCloseTo(-30, 5);
    expect(mid.peakHoldDb).toBe(0);

    // After 300ms: level reaches floor (-60 dB), peak hold still at 0 dB (<1000ms)
    const decayed = stepMeterBallistics(mid, -60, 300);
    expect(decayed.levelDb).toBe(-60);
    expect(decayed.peakHoldDb).toBe(0);

    // At 1000ms: peak hold begins releasing
    const holdEnd = stepMeterBallistics(decayed, -60, 1000);
    expect(holdEnd.peakHoldDb).toBe(0);

    // At 1150ms (150ms past hold): peak hold has fallen 30 dB to -30 dB
    const releasing = stepMeterBallistics(holdEnd, -60, 1150);
    expect(releasing.peakHoldDb).toBeCloseTo(-30, 5);
  });
});
