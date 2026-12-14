export const CLIPPER_BAR_COUNT = 120;

export function normalizeWaveform120(peaks: number[], targetBars = CLIPPER_BAR_COUNT): number[] {
  if (peaks.length === 0 || targetBars <= 0) return [];
  const out: number[] = [];
  for (let i = 0; i < targetBars; i += 1) {
    const srcIdx = Math.min(peaks.length - 1, Math.floor((i * peaks.length) / targetBars));
    const raw = peaks[srcIdx] ?? 0;
    const clamped = Number.isFinite(raw) ? Math.max(0.08, Math.min(1, raw)) : 0.08;
    out.push(clamped);
  }
  return out;
}

export function computeMinGapMs(durationMs: number): number {
  if (durationMs <= 1) return 1;
  if (durationMs >= 1000) return 250;
  return Math.max(1, Math.floor(durationMs / 4));
}

export function clampTrimRange(
  nextStartMs: number,
  nextEndMs: number,
  durationMs: number,
): { startMs: number; endMs: number } {
  const safeDuration = Math.max(1, Math.round(durationMs));
  const minGap = computeMinGapMs(safeDuration);
  const clampedStart = Math.max(0, Math.min(safeDuration - minGap, Math.round(nextStartMs)));
  const clampedEnd = Math.max(clampedStart + minGap, Math.min(safeDuration, Math.round(nextEndMs)));
  return { startMs: clampedStart, endMs: clampedEnd };
}

export function formatSecondsMs(ms: number): string {
  return `${(Math.max(0, ms) / 1000).toFixed(2)}s`;
}
