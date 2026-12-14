import { memo, useCallback, useEffect, useId, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import {
  checkReservedShortcut,
  formatKeyboardEventToShortcut,
  formatShortcutBadge,
  isBareTypingKey,
} from '../utils/hotkeyUtils';
import styles from './HotkeyRecorder.module.css';

export interface HotkeyRecorderProps {
  value: string | null | undefined;
  variant?: 'shortcut' | 'ptt';
  label?: string;
  placeholder?: string;
  disabled?: boolean;
  panicShortcut?: string | null;
  toggleShortcut?: string | null;
  reservedShortcuts?: ReadonlyArray<{ shortcut: string; reason: string }>;
  externalError?: string | null;
  compact?: boolean;
  onChange: (nextValue: string | null) => void;
  onRecordingChange?: (recording: boolean) => void;
}

export const HotkeyRecorder = memo(function HotkeyRecorder({
  value,
  variant = 'shortcut',
  label,
  placeholder = 'Unbound',
  disabled = false,
  panicShortcut = 'Shift+Esc',
  toggleShortcut = null,
  reservedShortcuts,
  externalError = null,
  compact = false,
  onChange,
  onRecordingChange,
}: HotkeyRecorderProps) {
  const hintId = useId();
  const errorId = useId();
  const captureBtnRef = useRef<HTMLButtonElement>(null);
  const recordingRef = useRef(false);
  const onRecordingChangeRef = useRef(onRecordingChange);
  onRecordingChangeRef.current = onRecordingChange;

  const [isRecording, setIsRecording] = useState(false);
  const [livePreview, setLivePreview] = useState<string>('');
  const [pendingBareKey, setPendingBareKey] = useState<string | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);

  const stopRecording = useCallback(() => {
    if (recordingRef.current) {
      recordingRef.current = false;
      onRecordingChangeRef.current?.(false);
    }
    setIsRecording(false);
    setLivePreview('');
  }, []);

  const startRecording = useCallback(() => {
    if (disabled) return;
    setLocalError(null);
    setPendingBareKey(null);
    setLivePreview(
      variant === 'ptt'
        ? 'Press any key or Mouse4/5…'
        : 'Press key combo… (Esc cancel, Backspace clear)',
    );
    setIsRecording(true);
    if (!recordingRef.current) {
      recordingRef.current = true;
      onRecordingChangeRef.current?.(true);
    }
    requestAnimationFrame(() => captureBtnRef.current?.focus());
  }, [disabled, variant]);

  useEffect(() => {
    return () => {
      if (recordingRef.current) {
        recordingRef.current = false;
        onRecordingChangeRef.current?.(false);
      }
    };
  }, []);

  const commitValue = useCallback(
    (next: string | null) => {
      stopRecording();
      setPendingBareKey(null);
      setLocalError(null);
      onChange(next);
    },
    [onChange, stopRecording],
  );

  const handleKeyDown = useCallback(
    (event: KeyboardEvent<HTMLButtonElement>) => {
      if (!isRecording) {
        return;
      }

      event.preventDefault();
      event.stopPropagation();

      const noMods = !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey;
      if (noMods && event.key === 'Escape') {
        stopRecording();
        return;
      }

      if (noMods && (event.key === 'Backspace' || event.key === 'Delete')) {
        commitValue(null);
        return;
      }

      const formatted = formatKeyboardEventToShortcut(event);
      if (formatted.isModifierOnly) {
        setLivePreview(formatted.pendingPreview);
        return;
      }

      if (!formatted.shortcut) {
        setLocalError('Unsupported key. Use letters, numbers, F1–F24, Numpad, or modifiers.');
        stopRecording();
        return;
      }

      if (variant === 'shortcut') {
        const reservedReason = checkReservedShortcut(formatted.shortcut, {
          panicShortcut,
          toggleShortcut,
          reservedShortcuts,
        });
        if (reservedReason) {
          setLocalError(reservedReason);
          stopRecording();
          return;
        }

        if (isBareTypingKey(formatted.shortcut)) {
          stopRecording();
          setLocalError(null);
          setPendingBareKey(formatted.shortcut);
          return;
        }
      }

      commitValue(formatted.shortcut);
    },
    [
      commitValue,
      isRecording,
      panicShortcut,
      reservedShortcuts,
      stopRecording,
      toggleShortcut,
      variant,
    ],
  );

  const handleMouseDown = useCallback(
    (event: MouseEvent<HTMLButtonElement>) => {
      if (!isRecording || variant !== 'ptt') return;
      if (event.button === 3) {
        event.preventDefault();
        event.stopPropagation();
        commitValue('Mouse4');
      } else if (event.button === 4) {
        event.preventDefault();
        event.stopPropagation();
        commitValue('Mouse5');
      }
    },
    [commitValue, isRecording, variant],
  );

  const displayError = externalError || localError;
  const formattedBadge = value ? formatShortcutBadge(value) : null;

  return (
    <div className={`${styles.root} ${compact ? styles.compact : ''}`}>
      {label ? <span className={styles.label}>{label}</span> : null}

      <div className={styles.controlRow}>
        <button
          ref={captureBtnRef}
          type="button"
          disabled={disabled}
          className={`${styles.captureBtn} ${isRecording ? styles.captureBtnRecording : ''}`}
          aria-label={
            isRecording
              ? 'Recording key combination. Press Esc to cancel or Backspace to clear.'
              : label
                ? `${label}: ${formattedBadge ?? placeholder}. Click to record shortcut.`
                : `Shortcut ${formattedBadge ?? placeholder}. Click to record.`
          }
          aria-pressed={isRecording}
          aria-describedby={displayError ? errorId : hintId}
          onClick={() => {
            if (isRecording) {
              stopRecording();
            } else {
              startRecording();
            }
          }}
          onKeyDown={handleKeyDown}
          onMouseDown={handleMouseDown}
          onBlur={() => {
            if (isRecording) stopRecording();
          }}
        >
          {isRecording ? (
            <span className={styles.recordingText}>{livePreview}</span>
          ) : formattedBadge ? (
            <span className={styles.boundBadge}>{formattedBadge}</span>
          ) : (
            <span className={styles.placeholderText}>{placeholder}</span>
          )}
          <span className={styles.actionHint}>{isRecording ? 'Cancel' : 'Record'}</span>
        </button>

        {value && !disabled ? (
          <button
            type="button"
            className={styles.clearBtn}
            aria-label={label ? `Clear ${label}` : 'Clear shortcut'}
            onClick={() => {
              setPendingBareKey(null);
              setLocalError(null);
              stopRecording();
              onChange(null);
            }}
          >
            Clear
          </button>
        ) : null}
      </div>

      <span id={hintId} className={styles.hint}>
        {isRecording
          ? 'Press Esc to cancel, Backspace to clear.'
          : variant === 'ptt'
            ? 'Click and press any key or Mouse4/5 side button.'
            : 'Click and press a modifier + key (e.g. F8 or Ctrl+Alt+1).'}
      </span>

      {pendingBareKey ? (
        <div className={styles.warningBox} role="alert">
          <p className={styles.warningText}>
            Binding bare <kbd className={styles.inlineKbd}>{formatShortcutBadge(pendingBareKey)}</kbd>{' '}
            without Ctrl, Alt, or Shift will trigger while typing in other apps.
          </p>
          <div className={styles.warningActions}>
            <button
              type="button"
              className={styles.warningConfirmBtn}
              onClick={() => commitValue(pendingBareKey)}
            >
              Use {formatShortcutBadge(pendingBareKey)} Anyway
            </button>
            <button
              type="button"
              className={styles.warningCancelBtn}
              onClick={() => setPendingBareKey(null)}
            >
              Cancel
            </button>
          </div>
        </div>
      ) : null}

      {displayError ? (
        <div id={errorId} className={styles.errorBox} role="alert">
          {displayError}
        </div>
      ) : null}
    </div>
  );
});
