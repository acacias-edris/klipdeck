/**
 * Checks whether the user prefers reduced motion/haptic stimulation.
 */
export function isReducedMotionPreferred(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

/**
 * Fires subtle tactile vibration on supported Android/mobile browsers unless reduced motion is preferred.
 */
export function triggerTactileHaptic(
  pattern: number | number[],
  prefersReducedMotion = isReducedMotionPreferred(),
): void {
  if (prefersReducedMotion) return;
  try {
    if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
      navigator.vibrate(pattern);
    }
  } catch {
    // Ignore unsupported or blocked vibration calls
  }
}
