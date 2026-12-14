import { memo, useCallback, useEffect, useRef, useState } from 'react';
import styles from './OledDimOverlay.module.css';

export const OLED_DIM_IDLE_MS = 20000;

export interface OledDimOverlayProps {
  enabled: boolean;
  idleTimeoutMs?: number;
  onDimChange?: (isDimmed: boolean) => void;
}

export const OledDimOverlay = memo(function OledDimOverlay({
  enabled,
  idleTimeoutMs = OLED_DIM_IDLE_MS,
  onDimChange,
}: OledDimOverlayProps) {
  const [isDimmed, setIsDimmed] = useState(false);
  const idleTimerRef = useRef<number | null>(null);
  const overlayBtnRef = useRef<HTMLButtonElement | null>(null);

  const clearIdleTimer = useCallback(() => {
    if (idleTimerRef.current !== null) {
      window.clearTimeout(idleTimerRef.current);
      idleTimerRef.current = null;
    }
  }, []);

  const scheduleDim = useCallback(() => {
    clearIdleTimer();
    if (!enabled) return;
    idleTimerRef.current = window.setTimeout(() => {
      setIsDimmed(true);
    }, idleTimeoutMs);
  }, [clearIdleTimer, enabled, idleTimeoutMs]);

  useEffect(() => {
    onDimChange?.(isDimmed);
  }, [isDimmed, onDimChange]);

  useEffect(() => {
    if (!enabled) {
      clearIdleTimer();
      setIsDimmed(false);
      return;
    }

    if (isDimmed) {
      clearIdleTimer();
      overlayBtnRef.current?.focus();
      return;
    }

    scheduleDim();

    const handleActivity = () => {
      scheduleDim();
    };

    window.addEventListener('pointerdown', handleActivity, { passive: true });
    window.addEventListener('pointermove', handleActivity, { passive: true });
    window.addEventListener('touchstart', handleActivity, { passive: true });
    window.addEventListener('keydown', handleActivity);

    return () => {
      clearIdleTimer();
      window.removeEventListener('pointerdown', handleActivity);
      window.removeEventListener('pointermove', handleActivity);
      window.removeEventListener('touchstart', handleActivity);
      window.removeEventListener('keydown', handleActivity);
    };
  }, [clearIdleTimer, enabled, isDimmed, scheduleDim]);

  const wakeFromDim = useCallback(() => {
    setIsDimmed(false);
  }, []);

  const handlePointerDown = useCallback((event: React.PointerEvent<HTMLButtonElement>) => {
    event.stopPropagation();
    event.preventDefault();
  }, []);

  const handlePointerUp = useCallback((event: React.PointerEvent<HTMLButtonElement>) => {
    event.stopPropagation();
    event.preventDefault();
  }, []);

  const handleTouchStart = useCallback((event: React.TouchEvent<HTMLButtonElement>) => {
    event.stopPropagation();
  }, []);

  const handleTouchEnd = useCallback((event: React.TouchEvent<HTMLButtonElement>) => {
    event.stopPropagation();
  }, []);

  const handleClick = useCallback(
    (event: React.MouseEvent<HTMLButtonElement>) => {
      event.stopPropagation();
      event.preventDefault();
      wakeFromDim();
    },
    [wakeFromDim],
  );

  const handleKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (event.key === 'Enter' || event.key === ' ' || event.key === 'Escape') {
        event.stopPropagation();
        event.preventDefault();
        wakeFromDim();
      }
    },
    [wakeFromDim],
  );

  if (!enabled || !isDimmed) {
    return null;
  }

  return (
    <button
      ref={overlayBtnRef}
      type="button"
      className={styles.overlay}
      aria-label="OLED Battery Saver active. Tap anywhere to wake deck."
      data-testid="oled-dim-overlay"
      onPointerDown={handlePointerDown}
      onPointerUp={handlePointerUp}
      onTouchStart={handleTouchStart}
      onTouchEnd={handleTouchEnd}
      onClick={handleClick}
      onKeyDown={handleKeyDown}
    >
      <span className={styles.statusDot} aria-hidden="true" />
      <span className={styles.hintTitle}>OLED Battery Saver</span>
      <span className={styles.hintSub}>Tap anywhere to wake</span>
    </button>
  );
});
