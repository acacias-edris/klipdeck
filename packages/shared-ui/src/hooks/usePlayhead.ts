import { useEffect, useRef } from 'react';

export interface UsePlayheadOptions {
  isPlaying: boolean;
  durationSec: number;
  startedAtMs?: number;
  initialProgress?: number;
  loop?: boolean;
  triggerNonce?: number;
  ringCircumference: number;
  disablePlayheadMotion?: boolean;
  onProgressFrame?: (progress: number) => void;
  onComplete?: () => void;
}

export function computePlayheadProgress(
  elapsedMs: number,
  durationMs: number,
  loop: boolean,
): { progress: number; finished: boolean } {
  if (durationMs <= 0) {
    return { progress: 0, finished: true };
  }
  if (elapsedMs <= 0) {
    return { progress: 0, finished: false };
  }
  if (loop) {
    const wrapped = (elapsedMs % durationMs) / durationMs;
    return { progress: wrapped, finished: false };
  }
  const raw = elapsedMs / durationMs;
  if (raw >= 1) {
    return { progress: 1, finished: true };
  }
  return { progress: raw, finished: false };
}

export function usePlayhead({
  isPlaying,
  durationSec,
  startedAtMs,
  initialProgress = 0,
  loop = false,
  triggerNonce = 0,
  ringCircumference,
  disablePlayheadMotion = false,
  onProgressFrame,
  onComplete,
}: UsePlayheadOptions) {
  const ringCircleRef = useRef<SVGCircleElement | null>(null);
  const playheadTrackRef = useRef<HTMLSpanElement | null>(null);
  const progressRef = useRef<number>(isPlaying ? initialProgress : 0);
  const onCompleteRef = useRef(onComplete);
  const onProgressFrameRef = useRef(onProgressFrame);

  onCompleteRef.current = onComplete;
  onProgressFrameRef.current = onProgressFrame;

  useEffect(() => {
    const applyVisuals = (progress: number) => {
      const clamped = Math.max(0, Math.min(1, progress));
      progressRef.current = clamped;

      if (ringCircleRef.current) {
        const dashOffset = ringCircumference * (1 - clamped);
        ringCircleRef.current.style.strokeDashoffset = String(dashOffset);
      }

      if (playheadTrackRef.current) {
        playheadTrackRef.current.style.transform = disablePlayheadMotion
          ? 'translateX(0%)'
          : `translateX(${clamped * 100}%)`;
      }

      onProgressFrameRef.current?.(clamped);
    };

    if (!isPlaying) {
      applyVisuals(0);
      return;
    }

    const durationMs = Math.max(1, durationSec * 1000);
    const originMs =
      startedAtMs !== undefined
        ? startedAtMs
        : performance.now() - Math.max(0, Math.min(1, initialProgress)) * durationMs;

    const initialState = computePlayheadProgress(performance.now() - originMs, durationMs, loop);
    applyVisuals(initialState.progress);

    if (initialState.finished) {
      onCompleteRef.current?.();
      return;
    }

    let rafId = 0;
    let active = true;

    const tick = (nowMs: number) => {
      if (!active) return;
      const { progress, finished } = computePlayheadProgress(nowMs - originMs, durationMs, loop);
      applyVisuals(progress);

      if (finished) {
        active = false;
        onCompleteRef.current?.();
        return;
      }

      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);

    return () => {
      active = false;
      cancelAnimationFrame(rafId);
    };
  }, [
    disablePlayheadMotion,
    durationSec,
    initialProgress,
    isPlaying,
    loop,
    ringCircumference,
    startedAtMs,
    triggerNonce,
  ]);

  return {
    ringCircleRef,
    playheadTrackRef,
    progressRef,
  };
}
