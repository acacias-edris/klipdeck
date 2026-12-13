import { memo, useCallback, useEffect, useRef, useState } from 'react';
import styles from './PanicBar.module.css';

export interface PanicBarProps {
  activeVoices: number;
  shortcutHint?: string;
  compact?: boolean;
  onPanicStop: () => void;
  onPanicAnimationStart?: () => void;
}

export const PanicBar = memo(function PanicBar({
  activeVoices,
  shortcutHint = 'SHIFT+ESC',
  compact = false,
  onPanicStop,
  onPanicAnimationStart,
}: PanicBarProps) {
  const [isFading, setIsFading] = useState(false);
  const fadeTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (fadeTimerRef.current !== null) {
        window.clearTimeout(fadeTimerRef.current);
      }
    };
  }, []);

  const handleClick = useCallback(() => {
    // Hard rule M8: dispatch stop command BEFORE starting any visual fade
    onPanicStop();
    setIsFading(true);
    onPanicAnimationStart?.();
    if (fadeTimerRef.current !== null) {
      window.clearTimeout(fadeTimerRef.current);
    }
    fadeTimerRef.current = window.setTimeout(() => {
      setIsFading(false);
    }, 150);
  }, [onPanicAnimationStart, onPanicStop]);

  const voiceLabel =
    activeVoices === 1 ? '1 ACTIVE VOICE' : `${activeVoices} ACTIVE VOICES`;

  return (
    <div
      className={`${styles.bar} ${compact ? styles.compact : ''} ${isFading ? styles.panicking : ''}`}
      role="region"
      aria-label="Emergency audio stop"
      data-panicking={isFading ? 'true' : 'false'}
    >
      <div className={styles.statusCluster}>
        <span
          className={`${styles.dot} ${activeVoices > 0 ? styles.dotActive : ''}`}
          aria-hidden="true"
        />
        <span className={styles.voiceCounter}>{voiceLabel}</span>
        {!compact && shortcutHint ? (
          <span className={styles.shortcut}>KEY: {shortcutHint}</span>
        ) : null}
      </div>

      <button type="button" className={styles.panicButton} onClick={handleClick}>
        PANIC STOP ALL
      </button>
    </div>
  );
});
