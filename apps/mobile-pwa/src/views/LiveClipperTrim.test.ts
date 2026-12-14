import { describe, expect, it } from 'vitest';
import {
  CLIPPER_BAR_COUNT,
  clampTrimRange,
  formatSecondsMs,
  normalizeWaveform120,
} from './clipperMath';

describe('LiveClipperTrim helpers', () => {
  it('normalizes waveforms to 120 bars clamped between 0.08 and 1', () => {
    expect(normalizeWaveform120([])).toEqual([]);
    const bars = normalizeWaveform120([0, 0.5, 1.4, Number.NaN]);
    expect(bars).toHaveLength(CLIPPER_BAR_COUNT);
    expect(bars[0]).toBe(0.08);
    expect(bars[60]).toBe(1);
    expect(bars[119]).toBe(0.08);
  });

  it('clamps trim handles so startMs < endMs and bounds stay within durationMs', () => {
    expect(clampTrimRange(-100, 12000, 10000)).toEqual({ startMs: 0, endMs: 10000 });
    expect(clampTrimRange(9900, 9950, 10000)).toEqual({ startMs: 9750, endMs: 10000 });
    expect(clampTrimRange(4000, 3900, 10000)).toEqual({ startMs: 4000, endMs: 4250 });
  });

  it('formats milliseconds into tabular seconds', () => {
    expect(formatSecondsMs(0)).toBe('0.00s');
    expect(formatSecondsMs(1250)).toBe('1.25s');
    expect(formatSecondsMs(10000)).toBe('10.00s');
  });
});
