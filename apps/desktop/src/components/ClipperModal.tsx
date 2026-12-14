import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { BoardProfile, SoundPad } from '@klipdeck/shared-ui';
import {
  formatIpcError,
  isTauriRuntime,
  requestClipSnapshot,
  saveTrimmedClip,
} from '../api/tauriClient';
import type { ClipSnapshotDto, PreviewMode } from '../types/ipc';
import styles from './ClipperModal.module.css';

export interface ClipperModalProps {
  isOpen: boolean;
  profiles: BoardProfile[];
  activeBoardId: string;
  previewMode?: PreviewMode | null;
  onSaved?: (pad: SoundPad) => void;
  onClose: () => void;
}

const MIN_TRIM_SPAN_MS = 200;

function formatSeconds(ms: number): string {
  return `${(Math.max(0, ms) / 1000).toFixed(2)}s`;
}

function buildPreviewSnapshot(durationMs: number): ClipSnapshotDto {
  const bars = 120;
  const peak_waveform = Array.from({ length: bars }, (_, idx) => {
    const wave =
      0.35 +
      0.32 * Math.abs(Math.sin(idx * 0.21)) +
      0.24 * Math.abs(Math.cos(idx * 0.47));
    return Math.min(0.98, Math.max(0.12, Number(wave.toFixed(2))));
  });
  return {
    clip_id: `preview-clip-${durationMs}`,
    duration_ms: durationMs,
    peak_waveform,
    sample_rate_hz: 48000,
  };
}

export const ClipperModal = memo(function ClipperModal({
  isOpen,
  profiles,
  activeBoardId,
  previewMode = null,
  onSaved,
  onClose,
}: ClipperModalProps) {
  const [windowDurationMs, setWindowDurationMs] = useState<10000 | 30000>(10000);
  const [snapshot, setSnapshot] = useState<ClipSnapshotDto | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const [startMs, setStartMs] = useState(0);
  const [endMs, setEndMs] = useState(10000);
  const [title, setTitle] = useState('');
  const [targetBoardId, setTargetBoardId] = useState(activeBoardId);

  const waveformRef = useRef<HTMLDivElement>(null);
  const draggingHandleRef = useRef<'start' | 'end' | null>(null);
  const titleInputRef = useRef<HTMLInputElement>(null);
  const closeBtnRef = useRef<HTMLButtonElement>(null);

  const boardOptions = useMemo(() => {
    const options: Array<{ id: string; label: string }> = [];
    for (const profile of profiles) {
      for (const board of profile.boards) {
        options.push({
          id: board.id,
          label: `${profile.name} / ${board.name}`,
        });
      }
    }
    return options;
  }, [profiles]);

  const loadSnapshot = useCallback(
    async (requestedMs: 10000 | 30000) => {
      if (previewMode || !isTauriRuntime()) {
        setIsLoading(false);
        if (previewMode === 'empty') {
          setErrorMsg(null);
          setSnapshot({
            clip_id: 'preview-empty',
            duration_ms: 0,
            peak_waveform: [],
            sample_rate_hz: 48000,
          });
          setStartMs(0);
          setEndMs(0);
          return;
        }
        if (previewMode === 'error') {
          setSnapshot(null);
          setErrorMsg(
            'Loopback capture buffer is unavailable. Check audio device routing and retry.',
          );
          return;
        }
        if (previewMode) {
          setErrorMsg(null);
          const previewSnap = buildPreviewSnapshot(requestedMs);
          setSnapshot(previewSnap);
          setStartMs(Math.round(previewSnap.duration_ms * 0.2));
          setEndMs(previewSnap.duration_ms);
          return;
        }
        setSnapshot(null);
        setErrorMsg(
          'Tauri desktop runtime is unavailable. Launch the desktop app to capture live loopback audio.',
        );
        return;
      }

      setIsLoading(true);
      setErrorMsg(null);
      try {
        const snap = await requestClipSnapshot(requestedMs);
        setSnapshot(snap);
        setStartMs(0);
        setEndMs(snap.duration_ms);
      } catch (err) {
        setErrorMsg(formatIpcError(err));
      } finally {
        setIsLoading(false);
      }
    },
    [previewMode],
  );

  useEffect(() => {
    if (!isOpen) return;
    setTargetBoardId(activeBoardId || boardOptions[0]?.id || '');
    setTitle('');
    setIsSaving(false);
    void loadSnapshot(windowDurationMs);
    requestAnimationFrame(() => closeBtnRef.current?.focus());
  }, [activeBoardId, boardOptions, isOpen, loadSnapshot, windowDurationMs]);

  const totalDurationMs = snapshot?.duration_ms ?? 0;

  const updateTrimFromClientX = useCallback(
    (handle: 'start' | 'end', clientX: number) => {
      const box = waveformRef.current;
      if (!box || totalDurationMs <= 0) return;
      const rect = box.getBoundingClientRect();
      if (rect.width <= 0) return;
      const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
      const ms = Math.round(ratio * totalDurationMs);
      const minSpan = Math.min(MIN_TRIM_SPAN_MS, totalDurationMs);

      if (handle === 'start') {
        setStartMs(Math.max(0, Math.min(ms, endMs - minSpan)));
      } else {
        setEndMs(Math.min(totalDurationMs, Math.max(ms, startMs + minSpan)));
      }
    },
    [endMs, startMs, totalDurationMs],
  );

  const handleTrackPointerMove = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      if (!draggingHandleRef.current) return;
      updateTrimFromClientX(draggingHandleRef.current, event.clientX);
    },
    [updateTrimFromClientX],
  );

  const handleTrackPointerEnd = useCallback((event: React.PointerEvent<HTMLDivElement>) => {
    if (!draggingHandleRef.current) return;
    draggingHandleRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  }, []);

  const startHandleDrag = useCallback(
    (handle: 'start' | 'end') => (event: React.PointerEvent<HTMLButtonElement>) => {
      event.stopPropagation();
      draggingHandleRef.current = handle;
      waveformRef.current?.setPointerCapture(event.pointerId);
      updateTrimFromClientX(handle, event.clientX);
    },
    [updateTrimFromClientX],
  );

  const handleTrimHandleKeyDown = useCallback(
    (handle: 'start' | 'end') => (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (totalDurationMs <= 0) return;
      const step = event.shiftKey ? 500 : 100;
      const minSpan = Math.min(MIN_TRIM_SPAN_MS, totalDurationMs);
      if (event.key === 'ArrowLeft') {
        event.preventDefault();
        if (handle === 'start') {
          setStartMs((prev) => Math.max(0, prev - step));
        } else {
          setEndMs((prev) => Math.max(startMs + minSpan, prev - step));
        }
      } else if (event.key === 'ArrowRight') {
        event.preventDefault();
        if (handle === 'start') {
          setStartMs((prev) => Math.min(endMs - minSpan, prev + step));
        } else {
          setEndMs((prev) => Math.min(totalDurationMs, prev + step));
        }
      }
    },
    [endMs, startMs, totalDurationMs],
  );

  const handleSave = useCallback(
    async (event: React.FormEvent) => {
      event.preventDefault();
      if (!snapshot || totalDurationMs <= 0) return;
      if (!targetBoardId) {
        setErrorMsg('Select or create a board before saving this clip.');
        return;
      }

      const trimmedTitle = title.trim() || `Clip ${formatSeconds(endMs - startMs)}`;

      if (previewMode) {
        onSaved?.({
          id: `preview-clip-${Date.now()}`,
          board_id: targetBoardId,
          title: trimmedTitle,
          file_path: 'preview/clip.wav',
          mode: 'OneShot',
          bus: 'sfx',
          category: 'reaction',
          lufs_gain_db: 0,
          measured_lufs: -14.0,
          user_gain_db: 0,
          duration_ms: Math.max(100, endMs - startMs),
          peak_waveform: snapshot.peak_waveform.slice(0, 24),
          tags: ['clip'],
          sort_order: 99,
        });
        onClose();
        return;
      }

      setIsSaving(true);
      setErrorMsg(null);
      try {
        const savedPad = await saveTrimmedClip({
          startMs,
          endMs,
          title: trimmedTitle,
          boardId: targetBoardId,
        });
        onSaved?.(savedPad);
        onClose();
      } catch (err) {
        setErrorMsg(formatIpcError(err));
      } finally {
        setIsSaving(false);
      }
    },
    [endMs, onClose, onSaved, previewMode, snapshot, startMs, targetBoardId, title, totalDurationMs],
  );

  if (!isOpen) return null;

  const isEmpty = !isLoading && snapshot !== null && (snapshot.duration_ms <= 0 || snapshot.peak_waveform.length === 0);
  const startPct = totalDurationMs > 0 ? (startMs / totalDurationMs) * 100 : 0;
  const endPct = totalDurationMs > 0 ? (endMs / totalDurationMs) * 100 : 100;
  const minSpan = Math.min(MIN_TRIM_SPAN_MS, totalDurationMs);

  return (
    <div className={styles.backdrop} role="presentation" onClick={onClose}>
      <div
        className={styles.modal}
        role="dialog"
        aria-modal="true"
        aria-labelledby="clipper-modal-title"
        onClick={(event) => event.stopPropagation()}
      >
        <div className={styles.header}>
          <div className={styles.titleCluster}>
            <span className={styles.clipperBadge}>LOOPBACK CAPTURE</span>
            <h2 id="clipper-modal-title" className={styles.title}>
              Clip &amp; Trim Loopback Audio
            </h2>
          </div>

          <div className={styles.headerActions}>
            <div className={styles.durationSwitch} role="group" aria-label="Loopback window length">
              {([10000, 30000] as const).map((ms) => (
                <button
                  key={ms}
                  type="button"
                  aria-pressed={windowDurationMs === ms}
                  className={`${styles.durationBtn} ${
                    windowDurationMs === ms ? styles.durationBtnActive : ''
                  }`}
                  onClick={() => setWindowDurationMs(ms)}
                >
                  Last {ms / 1000}s
                </button>
              ))}
            </div>

            <button
              ref={closeBtnRef}
              type="button"
              className={styles.closeBtn}
              onClick={onClose}
            >
              Close
            </button>
          </div>
        </div>

        {isLoading ? (
          <div className={styles.loadingState} role="status" aria-live="polite">
            <div className={styles.skeletonWave} aria-hidden="true" />
            <span className={styles.loadingLabel}>
              Capturing last {windowDurationMs / 1000}s loopback buffer…
            </span>
          </div>
        ) : errorMsg && !snapshot ? (
          <div className={styles.errorBanner} role="alert">
            <p className={styles.errorCopy}>{errorMsg}</p>
            <button
              type="button"
              className={styles.retryBtn}
              onClick={() => void loadSnapshot(windowDurationMs)}
            >
              Retry Snapshot
            </button>
          </div>
        ) : isEmpty ? (
          <div className={styles.emptyState} role="status">
            <h3 className={styles.emptyTitle}>No Recent Loopback Audio Captured</h3>
            <p className={styles.emptyCopy}>
              Play voice comms or game audio through your loopback endpoint, then capture again.
            </p>
            <button
              type="button"
              className={styles.refreshBtn}
              onClick={() => void loadSnapshot(windowDurationMs)}
            >
              Capture Again
            </button>
          </div>
        ) : snapshot ? (
          <form className={styles.form} onSubmit={(e) => void handleSave(e)}>
            {errorMsg ? (
              <div className={styles.inlineError} role="alert">
                {errorMsg}
              </div>
            ) : null}

            <div className={styles.telemetryStrip}>
              <span>
                Start: <strong className={styles.monoNum}>{formatSeconds(startMs)}</strong>
              </span>
              <span>
                End: <strong className={styles.monoNum}>{formatSeconds(endMs)}</strong>
              </span>
              <span>
                Clip Length:{' '}
                <strong className={styles.monoHighlight}>
                  {formatSeconds(endMs - startMs)}
                </strong>
              </span>
              <span className={styles.sampleRate}>
                <span className={styles.monoNum}>
                  {(snapshot.sample_rate_hz / 1000).toFixed(0)} kHz
                </span>{' '}
                PCM
              </span>
            </div>

            <div
              ref={waveformRef}
              className={styles.waveformStage}
              onPointerMove={handleTrackPointerMove}
              onPointerUp={handleTrackPointerEnd}
              onPointerCancel={handleTrackPointerEnd}
            >
              <div
                className={styles.dimLeft}
                style={{ width: `${startPct}%` }}
                aria-hidden="true"
              />
              <div
                className={styles.dimRight}
                style={{ width: `${Math.max(0, 100 - endPct)}%` }}
                aria-hidden="true"
              />

              <div
                className={styles.selectionBand}
                style={{
                  left: `${startPct}%`,
                  width: `${Math.max(0, endPct - startPct)}%`,
                }}
                aria-hidden="true"
              />

              <div className={styles.barsRow} aria-hidden="true">
                {snapshot.peak_waveform.map((peak, index) => {
                  const pctPos = ((index + 0.5) / snapshot.peak_waveform.length) * 100;
                  const inside = pctPos >= startPct && pctPos <= endPct;
                  const heightPct = Math.round(Math.max(0.08, Math.min(1, peak)) * 100);
                  return (
                    <span
                      key={index}
                      className={`${styles.bar} ${inside ? styles.barSelected : ''}`}
                      style={{ height: `${heightPct}%` }}
                    />
                  );
                })}
              </div>

              <button
                type="button"
                className={styles.trimHandle}
                style={{ left: `${startPct}%` }}
                aria-label={`Trim start handle (${formatSeconds(startMs)})`}
                onPointerDown={startHandleDrag('start')}
                onKeyDown={handleTrimHandleKeyDown('start')}
              >
                <span className={styles.handleGrip} aria-hidden="true" />
              </button>

              <button
                type="button"
                className={styles.trimHandle}
                style={{ left: `${endPct}%` }}
                aria-label={`Trim end handle (${formatSeconds(endMs)})`}
                onPointerDown={startHandleDrag('end')}
                onKeyDown={handleTrimHandleKeyDown('end')}
              >
                <span className={styles.handleGrip} aria-hidden="true" />
              </button>
            </div>

            <div className={styles.rangeGrid}>
              <label className={styles.rangeLabel}>
                <span className={styles.fieldCaption}>
                  Start Offset (<span className={styles.monoNum}>{formatSeconds(startMs)}</span>)
                </span>
                <input
                  type="range"
                  min={0}
                  max={Math.max(0, endMs - minSpan)}
                  step={50}
                  value={startMs}
                  onChange={(e) => setStartMs(Number(e.target.value))}
                  className={styles.rangeInput}
                />
              </label>

              <label className={styles.rangeLabel}>
                <span className={styles.fieldCaption}>
                  End Offset (<span className={styles.monoNum}>{formatSeconds(endMs)}</span>)
                </span>
                <input
                  type="range"
                  min={Math.min(totalDurationMs, startMs + minSpan)}
                  max={totalDurationMs}
                  step={50}
                  value={endMs}
                  onChange={(e) => setEndMs(Number(e.target.value))}
                  className={styles.rangeInput}
                />
              </label>
            </div>

            <div className={styles.fieldsRow}>
              <div className={styles.fieldGroup}>
                <label htmlFor="clipper-title-input" className={styles.fieldCaption}>
                  Pad Title
                </label>
                <input
                  ref={titleInputRef}
                  id="clipper-title-input"
                  name="clip-title"
                  type="text"
                  autoComplete="off"
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                  placeholder="Squad Clutch Reaction…"
                  className={styles.textInput}
                />
              </div>

              <div className={styles.fieldGroup}>
                <label htmlFor="clipper-board-select" className={styles.fieldCaption}>
                  Target Board
                </label>
                <select
                  id="clipper-board-select"
                  name="target-board"
                  value={targetBoardId}
                  onChange={(e) => setTargetBoardId(e.target.value)}
                  className={styles.selectInput}
                >
                  {boardOptions.length === 0 ? (
                    <option value="">No boards available</option>
                  ) : (
                    boardOptions.map((opt) => (
                      <option key={opt.id} value={opt.id}>
                        {opt.label}
                      </option>
                    ))
                  )}
                </select>
              </div>
            </div>

            <div className={styles.footer}>
              <button
                type="button"
                className={styles.refreshBtn}
                disabled={isSaving}
                onClick={() => void loadSnapshot(windowDurationMs)}
              >
                Re-Capture Buffer
              </button>

              <button
                type="submit"
                className={styles.saveBtn}
                disabled={isSaving || boardOptions.length === 0}
              >
                {isSaving ? 'Saving to Board…' : 'Save to Board'}
              </button>
            </div>
          </form>
        ) : null}
      </div>
    </div>
  );
});
