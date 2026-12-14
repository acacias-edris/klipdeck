import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ViewStateBanner, usePrefersReducedMotion } from '@klipdeck/shared-ui';
import type { ClipFlowStatus, ClipPreviewData } from '../hooks/useDeckSocket';
import { triggerTactileHaptic } from '../utils/haptics';
import {
  clampTrimRange,
  computeMinGapMs,
  formatSecondsMs,
  normalizeWaveform120,
} from './clipperMath';
import styles from './LiveClipperTrim.module.css';

export interface LiveClipperTrimProps {
  isOpen: boolean;
  status: ClipFlowStatus;
  clipPreview: ClipPreviewData | null;
  activeBoardId: string;
  activeBoardName?: string;
  errorMessage?: string | null;
  onRetrySnapshot: () => void;
  onSaveAndPlay: (params: {
    startMs: number;
    endMs: number;
    title: string;
    boardId: string;
  }) => void;
  onClose: () => void;
}

export const LiveClipperTrim = memo(function LiveClipperTrim({
  isOpen,
  status,
  clipPreview,
  activeBoardId,
  activeBoardName,
  errorMessage,
  onRetrySnapshot,
  onSaveAndPlay,
  onClose,
}: LiveClipperTrimProps) {
  const prefersReducedMotion = usePrefersReducedMotion();
  const [startMs, setStartMs] = useState(0);
  const [endMs, setEndMs] = useState(10000);
  const [title, setTitle] = useState('Friend Clip');

  const trackRef = useRef<HTMLDivElement | null>(null);
  const closeBtnRef = useRef<HTMLButtonElement | null>(null);
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const activeHandleRef = useRef<{ pointerId: number; handle: 'start' | 'end' } | null>(null);

  const durationMs = clipPreview?.durationMs ?? 0;
  const bars = useMemo(
    () => normalizeWaveform120(clipPreview?.peakWaveform ?? []),
    [clipPreview?.peakWaveform],
  );

  useEffect(() => {
    if (!isOpen) return;
    returnFocusRef.current =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    closeBtnRef.current?.focus();

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);

    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      returnFocusRef.current?.focus();
      returnFocusRef.current = null;
    };
  }, [isOpen, onClose]);

  useEffect(() => {
    if (!clipPreview) return;
    const safeDuration = Math.max(0, Math.round(clipPreview.durationMs));
    setStartMs(0);
    setEndMs(safeDuration);
    const now = new Date();
    const stamp = `${now.getHours().toString().padStart(2, '0')}:${now
      .getMinutes()
      .toString()
      .padStart(2, '0')}`;
    setTitle(`Friend Clip ${stamp}`);
  }, [clipPreview]);

  const effectiveViewState: 'default' | 'loading' | 'empty' | 'error' = useMemo(() => {
    if (status === 'error') return 'error';
    if (status === 'loading' || status === 'saving') return 'loading';
    if (status === 'empty' || !clipPreview || durationMs <= 0 || bars.length === 0) {
      return 'empty';
    }
    return 'default';
  }, [bars.length, clipPreview, durationMs, status]);

  const updateHandleFromClientX = useCallback(
    (handle: 'start' | 'end', clientX: number) => {
      const track = trackRef.current;
      if (!track || durationMs <= 0) return;
      const rect = track.getBoundingClientRect();
      if (rect.width <= 0) return;

      const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
      const rawMs = Math.round((ratio * durationMs) / 10) * 10;
      const minGap = computeMinGapMs(durationMs);

      if (handle === 'start') {
        setEndMs((curEnd) => {
          const nextStart = Math.max(0, Math.min(curEnd - minGap, rawMs));
          setStartMs(nextStart);
          return curEnd;
        });
      } else {
        setStartMs((curStart) => {
          const nextEnd = Math.min(durationMs, Math.max(curStart + minGap, rawMs));
          setEndMs(nextEnd);
          return curStart;
        });
      }
    },
    [durationMs],
  );

  const handlePointerDown = useCallback(
    (handle: 'start' | 'end') => (event: React.PointerEvent<HTMLButtonElement>) => {
      event.stopPropagation();
      event.preventDefault();
      activeHandleRef.current = { pointerId: event.pointerId, handle };
      event.currentTarget.setPointerCapture(event.pointerId);
      updateHandleFromClientX(handle, event.clientX);
    },
    [updateHandleFromClientX],
  );

  const handlePointerMove = useCallback(
    (event: React.PointerEvent<HTMLButtonElement>) => {
      const active = activeHandleRef.current;
      if (!active || active.pointerId !== event.pointerId) return;
      updateHandleFromClientX(active.handle, event.clientX);
    },
    [updateHandleFromClientX],
  );

  const handlePointerUp = useCallback((event: React.PointerEvent<HTMLButtonElement>) => {
    const active = activeHandleRef.current;
    if (!active || active.pointerId !== event.pointerId) return;
    activeHandleRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  }, []);

  const handleStartRangeChange = useCallback(
    (event: React.ChangeEvent<HTMLInputElement>) => {
      const next = Number(event.target.value);
      const minGap = computeMinGapMs(durationMs);
      setStartMs(Math.max(0, Math.min(endMs - minGap, next)));
    },
    [durationMs, endMs],
  );

  const handleEndRangeChange = useCallback(
    (event: React.ChangeEvent<HTMLInputElement>) => {
      const next = Number(event.target.value);
      const minGap = computeMinGapMs(durationMs);
      setEndMs(Math.min(durationMs, Math.max(startMs + minGap, next)));
    },
    [durationMs, startMs],
  );

  const handleRetryClick = useCallback(() => {
    triggerTactileHaptic(10, prefersReducedMotion);
    onRetrySnapshot();
  }, [onRetrySnapshot, prefersReducedMotion]);

  const handleSubmit = useCallback(
    (event: React.FormEvent<HTMLFormElement>) => {
      event.preventDefault();
      triggerTactileHaptic(14, prefersReducedMotion);
      const clamped = clampTrimRange(startMs, endMs, durationMs);
      onSaveAndPlay({
        startMs: clamped.startMs,
        endMs: clamped.endMs,
        title: title.trim() || 'Friend Clip',
        boardId: activeBoardId,
      });
    },
    [activeBoardId, durationMs, endMs, onSaveAndPlay, prefersReducedMotion, startMs, title],
  );

  const handleBackdropClick = useCallback(
    (event: React.MouseEvent<HTMLDivElement>) => {
      if (event.target === event.currentTarget) {
        onClose();
      }
    },
    [onClose],
  );

  if (!isOpen) return null;

  const minGap = computeMinGapMs(durationMs || 1);
  const startPct = durationMs > 0 ? (startMs / durationMs) * 100 : 0;
  const endPct = durationMs > 0 ? (endMs / durationMs) * 100 : 100;
  const selectionWidthPct = Math.max(0, endPct - startPct);
  const selectedDurationMs = Math.max(0, endMs - startMs);

  return (
    <div
      className={styles.backdrop}
      role="dialog"
      aria-modal="true"
      aria-labelledby="live-clipper-heading"
      onClick={handleBackdropClick}
    >
      <div className={styles.sheet}>
        <div className={styles.header}>
          <div className={styles.titleGroup}>
            <h2 id="live-clipper-heading" className={styles.heading}>
              {status === 'saving'
                ? 'Saving & Playing Clip…'
                : effectiveViewState === 'loading'
                  ? 'Capturing Last 10s…'
                  : 'Trim & Trigger Clip'}
            </h2>
          </div>

          <button
            ref={closeBtnRef}
            type="button"
            className={styles.closeBtn}
            aria-label="Close clipper"
            onClick={onClose}
          >
            Close
          </button>
        </div>

        {effectiveViewState === 'loading' ? (
          <>
            <div className={styles.loadingTrack} role="status" aria-live="polite">
              {Array.from({ length: 40 }).map((_, idx) => (
                <span
                  key={idx}
                  className={`${styles.skeletonBar} ${idx % 3 === 0 ? styles.skeletonBarTall : ''}`}
                  aria-hidden="true"
                />
              ))}
            </div>
            <p className={styles.loadingStatus}>
              {status === 'saving'
                ? 'Normalizing clip to -14.0 LUFS and triggering pad…'
                : 'Reading 30s loopback buffer from KlipDeck Desktop…'}
            </p>
          </>
        ) : effectiveViewState === 'empty' ? (
          <ViewStateBanner
            state="empty"
            compact
            title="No Loopback Audio Buffered"
            description="Play voice or game audio through KlipDeck for a few seconds, then capture a 10s clip."
            primaryActionLabel="Capture 10s"
            secondaryActionLabel="Close"
            onPrimaryAction={handleRetryClick}
            onSecondaryAction={onClose}
          />
        ) : effectiveViewState === 'error' ? (
          <ViewStateBanner
            state="error"
            compact
            title="Unable to Capture Clip"
            description={
              errorMessage ??
              'Unable to capture or save the loopback clip. Check your desktop connection and try again.'
            }
            primaryActionLabel="Retry Capture"
            secondaryActionLabel="Close"
            onPrimaryAction={handleRetryClick}
            onSecondaryAction={onClose}
          />
        ) : (
          <form className={styles.sheetForm} onSubmit={handleSubmit}>
            <div className={styles.telemetryRow}>
              <div className={styles.telemetryCell}>
                <span className={styles.telemetryLabel}>In</span>
                <span className={styles.telemetryValue}>{formatSecondsMs(startMs)}</span>
                <span className={styles.telemetryMs}>{Math.round(startMs)} ms</span>
              </div>
              <div className={styles.telemetryCell}>
                <span className={styles.telemetryLabel}>Selected</span>
                <span className={`${styles.telemetryValue} ${styles.telemetryAccent}`}>
                  {formatSecondsMs(selectedDurationMs)}
                </span>
                <span className={styles.telemetryMs}>{Math.round(selectedDurationMs)} ms</span>
              </div>
              <div className={styles.telemetryCell}>
                <span className={styles.telemetryLabel}>Out</span>
                <span className={styles.telemetryValue}>{formatSecondsMs(endMs)}</span>
                <span className={styles.telemetryMs}>{Math.round(endMs)} ms</span>
              </div>
            </div>

            <div className={styles.waveformCard}>
              <div ref={trackRef} className={styles.waveformTrack}>
                {bars.map((peak, index) => {
                  const barPct = ((index + 0.5) / bars.length) * 100;
                  const inside = barPct >= startPct && barPct <= endPct;
                  return (
                    <span
                      key={index}
                      className={`${styles.waveBar} ${inside ? styles.waveBarSelected : ''}`}
                      style={{ height: `${Math.round(peak * 100)}%` }}
                      aria-hidden="true"
                    />
                  );
                })}

                <div
                  className={styles.selectionShade}
                  style={{ left: `${startPct}%`, width: `${selectionWidthPct}%` }}
                  aria-hidden="true"
                />

                <button
                  type="button"
                  className={styles.trimHandle}
                  style={{ left: `${startPct}%` }}
                  aria-label={`Drag start trim handle (${formatSecondsMs(startMs)})`}
                  onPointerDown={handlePointerDown('start')}
                  onPointerMove={handlePointerMove}
                  onPointerUp={handlePointerUp}
                  onPointerCancel={handlePointerUp}
                >
                  <span className={styles.trimHandleLine} aria-hidden="true" />
                  <span className={styles.trimHandleGrip} aria-hidden="true" />
                </button>

                <button
                  type="button"
                  className={styles.trimHandle}
                  style={{ left: `${endPct}%` }}
                  aria-label={`Drag end trim handle (${formatSecondsMs(endMs)})`}
                  onPointerDown={handlePointerDown('end')}
                  onPointerMove={handlePointerMove}
                  onPointerUp={handlePointerUp}
                  onPointerCancel={handlePointerUp}
                >
                  <span className={styles.trimHandleLine} aria-hidden="true" />
                  <span className={styles.trimHandleGrip} aria-hidden="true" />
                </button>
              </div>

              <div className={styles.rangeGrid}>
                <label className={styles.rangeGroup}>
                  <span className={styles.rangeLabelRow}>
                    <span className={styles.rangeLabel}>Start Trim</span>
                    <span className={styles.rangeVal}>{formatSecondsMs(startMs)}</span>
                  </span>
                  <input
                    type="range"
                    className={styles.rangeInput}
                    min={0}
                    max={Math.max(0, durationMs - minGap)}
                    step={50}
                    value={startMs}
                    aria-label="Clip trim start milliseconds"
                    onChange={handleStartRangeChange}
                  />
                </label>

                <label className={styles.rangeGroup}>
                  <span className={styles.rangeLabelRow}>
                    <span className={styles.rangeLabel}>End Trim</span>
                    <span className={styles.rangeVal}>{formatSecondsMs(endMs)}</span>
                  </span>
                  <input
                    type="range"
                    className={styles.rangeInput}
                    min={minGap}
                    max={durationMs}
                    step={50}
                    value={endMs}
                    aria-label="Clip trim end milliseconds"
                    onChange={handleEndRangeChange}
                  />
                </label>
              </div>
            </div>

            <div className={styles.titleFieldGroup}>
              <div className={styles.fieldLabelRow}>
                <label htmlFor="clipper-pad-title" className={styles.fieldLabel}>
                  Pad Title
                </label>
                <span className={styles.boardTag}>
                  Board: {activeBoardName || activeBoardId || 'Active'}
                </span>
              </div>
              <input
                id="clipper-pad-title"
                name="clipTitle"
                type="text"
                autoComplete="off"
                className={styles.titleInput}
                maxLength={60}
                value={title}
                placeholder="Friend Clip"
                onChange={(e) => setTitle(e.target.value)}
              />
            </div>

            <div className={styles.actionRow}>
              <button type="button" className={styles.secondaryBtn} onClick={handleRetryClick}>
                Re-clip 10s
              </button>
              <button
                type="submit"
                className={styles.savePlayBtn}
                disabled={status === 'saving' || !activeBoardId}
              >
                Save &amp; Play Now
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
});
