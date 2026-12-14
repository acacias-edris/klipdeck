import { memo } from 'react';
import styles from './ViewStateBanner.module.css';

export interface ViewStateBannerProps {
  state: 'loading' | 'empty' | 'error';
  title?: string;
  description?: string;
  primaryActionLabel?: string;
  secondaryActionLabel?: string;
  compact?: boolean;
  onPrimaryAction?: () => void;
  onSecondaryAction?: () => void;
}

export const ViewStateBanner = memo(function ViewStateBanner({
  state,
  title,
  description,
  primaryActionLabel,
  secondaryActionLabel,
  compact = false,
  onPrimaryAction,
  onSecondaryAction,
}: ViewStateBannerProps) {
  if (state === 'loading') {
    const skeletonCount = compact ? 9 : 12;
    return (
      <section
        className={`${styles.loadingWrap} ${compact ? styles.compact : ''}`}
        role="status"
        aria-live="polite"
        aria-label={title ?? 'Loading soundboard profile'}
      >
        <div className={styles.loadingHeader}>
          <span className={styles.loadingTitle}>{title ?? 'Syncing 48 kHz Deck Cache…'}</span>
          <span className={styles.loadingSub}>
            {description ?? 'Decoding 64 KB headers for 0 ms pad triggers'}
          </span>
        </div>
        <div className={`${styles.skeletonGrid} ${compact ? styles.skeletonCompact : ''}`}>
          {Array.from({ length: skeletonCount }).map((_, idx) => (
            <div key={idx} className={styles.skeletonPad} aria-hidden="true">
              <div className={styles.skeletonPill} />
              <div className={styles.skeletonLine} />
              <div className={styles.skeletonLineShort} />
            </div>
          ))}
        </div>
      </section>
    );
  }

  const isError = state === 'error';

  return (
    <section
      className={`${styles.banner} ${isError ? styles.bannerError : styles.bannerEmpty}`}
      role={isError ? 'alert' : 'region'}
      aria-label={title ?? (isError ? 'Audio or connection error' : 'Empty soundboard')}
    >
      <div className={styles.badgeRow}>
        <span className={`${styles.stateBadge} ${isError ? styles.badgeError : styles.badgeEmpty}`}>
          {isError ? 'RECOVERY REQUIRED' : 'NO PADS LOADED'}
        </span>
      </div>

      <h2 className={styles.title}>
        {title ??
          (isError ? 'Audio Routing Stalled' : 'Drop Audio Clips or a .klipdeck Pack')}
      </h2>

      <p className={styles.description}>
        {description ??
          (isError
            ? 'The audio callback stalled over 500 ms. Playback switched to a silent clock. Check PipeWire or VB-Cable routing and rebind devices.'
            : 'Drop WAV, MP3, OGG, or FLAC clips onto this board. Clips normalize to -14.0 LUFS and cache only 64 KB headers in RAM.')}
      </p>

      <div className={styles.actions}>
        {onPrimaryAction ? (
          <button
            type="button"
            className={`${styles.primaryBtn} ${isError ? styles.primaryErrorBtn : ''}`}
            onClick={onPrimaryAction}
          >
            {primaryActionLabel ?? (isError ? 'Rebind Audio Devices' : 'Import Audio / .klipdeck')}
          </button>
        ) : null}

        {onSecondaryAction ? (
          <button type="button" className={styles.secondaryBtn} onClick={onSecondaryAction}>
            {secondaryActionLabel ?? (isError ? 'Run Health Check' : 'Load Starter Pack')}
          </button>
        ) : null}
      </div>
    </section>
  );
});
