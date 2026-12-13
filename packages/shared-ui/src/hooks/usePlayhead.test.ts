import { renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computePlayheadProgress, usePlayhead } from './usePlayhead';

describe('usePlayhead', () => {
  let rafCallbacks: Array<(ts: number) => void> = [];
  let nowValue = 0;

  beforeEach(() => {
    rafCallbacks = [];
    nowValue = 0;
    vi.spyOn(performance, 'now').mockImplementation(() => nowValue);
    vi.stubGlobal('requestAnimationFrame', (cb: (ts: number) => void) => {
      rafCallbacks.push(cb);
      return rafCallbacks.length;
    });
    vi.stubGlobal('cancelAnimationFrame', vi.fn());
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('advances 0 -> 1 over duration, resets on restart, and stops on panic/stop', () => {
    const onComplete = vi.fn();
    const onProgressFrame = vi.fn();
    const ringCircumference = 2 * Math.PI * 9;

    const { result, rerender } = renderHook(
      (props: { isPlaying: boolean; triggerNonce: number; startedAtMs?: number }) =>
        usePlayhead({
          isPlaying: props.isPlaying,
          durationSec: 2,
          startedAtMs: props.startedAtMs,
          triggerNonce: props.triggerNonce,
          ringCircumference,
          onProgressFrame,
          onComplete,
        }),
      {
        initialProps: { isPlaying: true, triggerNonce: 1, startedAtMs: 0 as number | undefined },
      },
    );

    expect(result.current.progressRef.current).toBe(0);

    // Advance 1000ms (halfway through 2000ms clip)
    nowValue = 1000;
    const cb1 = rafCallbacks.shift();
    cb1?.(1000);
    expect(result.current.progressRef.current).toBeCloseTo(0.5, 4);

    // Re-trigger RESTART mid-play: progress resets to 0
    nowValue = 1200;
    rerender({ isPlaying: true, triggerNonce: 2, startedAtMs: 1200 });
    expect(result.current.progressRef.current).toBe(0);

    // Stop / choke / panic -> progress immediately resets to 0 and rAF stops
    rerender({ isPlaying: false, triggerNonce: 2, startedAtMs: undefined });
    expect(result.current.progressRef.current).toBe(0);
    expect(onComplete).not.toHaveBeenCalled();
  });

  it('wraps loop progress back to 0 each cycle', () => {
    expect(computePlayheadProgress(2500, 1000, true)).toEqual({
      progress: 0.5,
      finished: false,
    });
    expect(computePlayheadProgress(1200, 1000, false)).toEqual({
      progress: 1,
      finished: true,
    });
  });
});
