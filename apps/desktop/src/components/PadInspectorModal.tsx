import {
  memo,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from 'react';
import {
  HotkeyRecorder,
  PLAY_MODE_LABELS,
  formatShortcutBadge,
  shortcutsMatch,
  type BoardProfile,
  type PlayMode,
  type SoundPad,
} from '@klipdeck/shared-ui';
import {
  deletePad,
  formatIpcError,
  isTauriRuntime,
  parseShortcutCommandError,
  setPadHotkey,
  updatePadMetadata,
} from '../api/tauriClient';
import type { PreviewMode, ShortcutSettings } from '../types/ipc';
import { useModalFocusTrap } from '../utils/a11y';
import styles from './PadInspectorModal.module.css';

export interface PadAnchorRect {
  top: number;
  left: number;
  right: number;
  bottom: number;
}

export interface PadInspectorModalProps {
  pad: SoundPad | null;
  anchorRect?: PadAnchorRect | null;
  activeProfile?: BoardProfile;
  shortcutSettings: ShortcutSettings;
  previewMode?: PreviewMode | null;
  onRecordingChange: (recording: boolean) => void;
  onPadUpdated: (pad: SoundPad, noticeText?: string) => void;
  onPadHotkeyClearedOnOther?: (otherPadId: string) => void;
  onPadDeleted: (padId: string, padTitle: string) => void;
  onClose: () => void;
}

interface PendingConflictState {
  shortcut: string;
  conflictPadId: string;
  conflictPadTitle: string;
}

const MAX_TITLE_LENGTH = 120;
const PLAY_MODES: ReadonlyArray<PlayMode> = ['OneShot', 'Restart', 'Toggle', 'Hold', 'Loop'];

function extractDisplayFileName(filePath: string): string {
  const base = filePath.split(/[\\/]/).pop() ?? filePath;
  const withoutPadPrefix = base.replace(/^pad-[0-9a-f]+-\d+_/i, '');
  return withoutPadPrefix.replace(/^upload-[0-9a-f]+-\d+_/i, '');
}

function formatGainDb(gainDb: number): string {
  const rounded = Math.round(gainDb * 10) / 10;
  return `${rounded > 0 ? '+' : ''}${rounded.toFixed(1)} dB`;
}

export const PadInspectorModal = memo(function PadInspectorModal({
  pad,
  anchorRect = null,
  activeProfile,
  shortcutSettings,
  previewMode = null,
  onRecordingChange,
  onPadUpdated,
  onPadHotkeyClearedOnOther,
  onPadDeleted,
  onClose,
}: PadInspectorModalProps) {
  const titleId = useId();
  const inputId = useId();
  const gainId = useId();
  const errorId = useId();
  const modalRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  const [draftTitle, setDraftTitle] = useState('');
  const [draftMode, setDraftMode] = useState<PlayMode>('OneShot');
  const [draftGainDb, setDraftGainDb] = useState(0);
  const [draftHotkey, setDraftHotkey] = useState<string | null>(null);
  const [isRecordingKey, setIsRecordingKey] = useState(false);

  const [isSavingMeta, setIsSavingMeta] = useState(false);
  const [isSavingHotkey, setIsSavingHotkey] = useState(false);
  const [isDeleting, setIsDeleting] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const [hotkeyError, setHotkeyError] = useState<string | null>(null);
  const [pendingConflict, setPendingConflict] = useState<PendingConflictState | null>(null);
  const [metaError, setMetaError] = useState<string | null>(null);

  useModalFocusTrap(Boolean(pad), modalRef, inputRef);

  useEffect(() => {
    if (!pad) {
      setIsRecordingKey(false);
      return;
    }
    setDraftTitle(pad.title);
    setDraftMode(pad.mode);
    setDraftGainDb(pad.user_gain_db);
    setDraftHotkey(pad.hotkey ?? null);
    setIsSavingMeta(false);
    setIsSavingHotkey(false);
    setIsDeleting(false);
    setConfirmDelete(false);
    setHotkeyError(null);
    setPendingConflict(null);
    setMetaError(null);
  }, [pad]);

  const handleRecordingChange = useCallback(
    (recording: boolean) => {
      setIsRecordingKey(recording);
      onRecordingChange(recording);
    },
    [onRecordingChange],
  );

  useEffect(() => {
    if (!pad) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.key === 'Escape' &&
        !event.shiftKey &&
        !isRecordingKey &&
        !event.defaultPrevented &&
        !isSavingMeta &&
        !isSavingHotkey &&
        !isDeleting
      ) {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [isDeleting, isRecordingKey, isSavingHotkey, isSavingMeta, onClose, pad]);

  const sourceFileName = useMemo(
    () => (pad ? extractDisplayFileName(pad.file_path) : ''),
    [pad],
  );

  const popoverStyle = useMemo(() => {
    if (!anchorRect || typeof window === 'undefined' || window.innerWidth < 860) {
      return undefined;
    }
    const popW = 430;
    const popH = 540;
    const margin = 16;
    const bottomSafe = 84;
    const preferredLeft = anchorRect.right + 10;
    const left =
      preferredLeft + popW <= window.innerWidth - margin
        ? preferredLeft
        : Math.max(margin, anchorRect.left - popW - 10);
    const maxTop = Math.max(margin, window.innerHeight - bottomSafe - popH);
    const top = Math.min(maxTop, Math.max(margin, anchorRect.top));
    return {
      position: 'fixed' as const,
      top: `${top}px`,
      left: `${left}px`,
      margin: 0,
    };
  }, [anchorRect]);

  const findPreviewConflict = useCallback(
    (combo: string): SoundPad | undefined => {
      if (!pad || !activeProfile) return undefined;
      for (const board of activeProfile.boards) {
        for (const candidate of board.pads) {
          if (
            candidate.id !== pad.id &&
            candidate.hotkey &&
            shortcutsMatch(candidate.hotkey, combo)
          ) {
            return candidate;
          }
        }
      }
      return undefined;
    },
    [activeProfile, pad],
  );

  const applyHotkeyChange = useCallback(
    async (nextCombo: string | null, forceReassign: boolean) => {
      if (!pad) return;
      setHotkeyError(null);
      setPendingConflict(null);

      if (previewMode || !isTauriRuntime()) {
        if (nextCombo) {
          const conflict = findPreviewConflict(nextCombo);
          if (conflict && !forceReassign) {
            setPendingConflict({
              shortcut: nextCombo,
              conflictPadId: conflict.id,
              conflictPadTitle: conflict.title,
            });
            return;
          }
          if (conflict && forceReassign) {
            onPadHotkeyClearedOnOther?.(conflict.id);
          }
        }
        setDraftHotkey(nextCombo);
        onPadUpdated(
          {
            ...pad,
            title: draftTitle.trim() || pad.title,
            mode: draftMode,
            user_gain_db: draftGainDb,
            hotkey: nextCombo ?? undefined,
          },
          nextCombo
            ? `Bound ${formatShortcutBadge(nextCombo)} to “${pad.title}”.`
            : `Cleared shortcut on “${pad.title}”.`,
        );
        return;
      }

      setIsSavingHotkey(true);
      try {
        const updated = await setPadHotkey(pad.id, nextCombo, forceReassign);
        setDraftHotkey(updated.hotkey ?? null);
        onPadUpdated(
          updated,
          updated.hotkey
            ? `Bound ${formatShortcutBadge(updated.hotkey)} to “${updated.title}”.`
            : `Cleared shortcut on “${updated.title}”.`,
        );
      } catch (err) {
        const structured = parseShortcutCommandError(err);
        if (
          structured?.kind === 'conflict_pad' &&
          structured.conflict_pad_id &&
          structured.conflict_pad_title &&
          nextCombo
        ) {
          setPendingConflict({
            shortcut: structured.shortcut ?? nextCombo,
            conflictPadId: structured.conflict_pad_id,
            conflictPadTitle: structured.conflict_pad_title,
          });
        } else {
          setHotkeyError(formatIpcError(err));
        }
      } finally {
        setIsSavingHotkey(false);
      }
    },
    [
      draftGainDb,
      draftMode,
      draftTitle,
      findPreviewConflict,
      onPadHotkeyClearedOnOther,
      onPadUpdated,
      pad,
      previewMode,
    ],
  );

  if (!pad) return null;

  const trimmedTitle = draftTitle.trim();
  const charCount = trimmedTitle.length;
  const isTooLong = charCount > MAX_TITLE_LENGTH;
  const isBusy = isSavingMeta || isSavingHotkey || isDeleting;
  const metaUnchanged =
    trimmedTitle === pad.title &&
    draftMode === pad.mode &&
    Math.abs(draftGainDb - pad.user_gain_db) < 0.05;

  const handleSaveMeta = async (event: FormEvent) => {
    event.preventDefault();
    if (isBusy) return;
    if (!trimmedTitle) {
      setMetaError('Enter a clip name before saving.');
      inputRef.current?.focus();
      return;
    }
    if (isTooLong) {
      setMetaError(`Use ${MAX_TITLE_LENGTH} characters or fewer.`);
      inputRef.current?.focus();
      return;
    }
    if (metaUnchanged) {
      onClose();
      return;
    }

    if (previewMode || !isTauriRuntime()) {
      onPadUpdated(
        {
          ...pad,
          title: trimmedTitle,
          mode: draftMode,
          user_gain_db: draftGainDb,
          hotkey: draftHotkey ?? undefined,
        },
        `Updated “${trimmedTitle}”.`,
      );
      onClose();
      return;
    }

    setIsSavingMeta(true);
    setMetaError(null);
    try {
      const updated = await updatePadMetadata({
        padId: pad.id,
        name: trimmedTitle,
        playMode: draftMode,
        gainDb: draftGainDb,
      });
      onPadUpdated(updated, `Updated “${updated.title}”.`);
      onClose();
    } catch (err) {
      setMetaError(formatIpcError(err));
    } finally {
      setIsSavingMeta(false);
    }
  };

  const handleDelete = async () => {
    if (isBusy) return;
    if (!confirmDelete) {
      setConfirmDelete(true);
      return;
    }
    if (previewMode || !isTauriRuntime()) {
      onPadDeleted(pad.id, pad.title);
      onClose();
      return;
    }
    setIsDeleting(true);
    setMetaError(null);
    try {
      await deletePad(pad.id);
      onPadDeleted(pad.id, pad.title);
      onClose();
    } catch (err) {
      setMetaError(formatIpcError(err));
    } finally {
      setIsDeleting(false);
    }
  };

  return (
    <div
      className={`${styles.backdrop} ${popoverStyle ? styles.backdropAnchored : ''}`}
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget && !isBusy) {
          onClose();
        }
      }}
    >
      <div
        ref={modalRef}
        className={styles.modal}
        style={popoverStyle}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
      >
        <header className={styles.header}>
          <div className={styles.headerText}>
            <h2 id={titleId} className={styles.title}>
              Pad Inspector
            </h2>
            {sourceFileName ? (
              <span className={styles.fileSource} title={sourceFileName}>
                {sourceFileName}
              </span>
            ) : null}
          </div>
          <button
            type="button"
            className={styles.closeBtn}
            disabled={isBusy}
            onClick={onClose}
          >
            Close
          </button>
        </header>

        <section className={styles.section} aria-label="Global shortcut assignment">
          <HotkeyRecorder
            label="Global Shortcut"
            value={draftHotkey}
            disabled={isBusy}
            panicShortcut={shortcutSettings.panic_shortcut}
            toggleShortcut={shortcutSettings.toggle_hotkeys_shortcut}
            externalError={hotkeyError}
            onRecordingChange={handleRecordingChange}
            onChange={(combo) => void applyHotkeyChange(combo, false)}
          />

          {!shortcutSettings.global_shortcuts_enabled && draftHotkey ? (
            <p className={styles.pausedHint}>
              Saved on this pad. Toggle <strong>Hotkeys: ON</strong> in the header when ready to
              arm it globally.
            </p>
          ) : null}

          {pendingConflict ? (
            <div className={styles.conflictBox} role="alert">
              <p className={styles.conflictText}>
                <kbd className={styles.inlineKbd}>
                  {formatShortcutBadge(pendingConflict.shortcut)}
                </kbd>{' '}
                is already bound to <strong>“{pendingConflict.conflictPadTitle}”</strong>.
              </p>
              <div className={styles.conflictActions}>
                <button
                  type="button"
                  className={styles.reassignBtn}
                  disabled={isBusy}
                  onClick={() => void applyHotkeyChange(pendingConflict.shortcut, true)}
                >
                  Reassign from {pendingConflict.conflictPadTitle}
                </button>
                <button
                  type="button"
                  className={styles.cancelSmallBtn}
                  onClick={() => setPendingConflict(null)}
                >
                  Cancel
                </button>
              </div>
            </div>
          ) : null}
        </section>

        <form className={styles.form} onSubmit={(e) => void handleSaveMeta(e)}>
          <div className={styles.field}>
            <div className={styles.labelRow}>
              <label htmlFor={inputId} className={styles.label}>
                Clip Title
              </label>
              <span className={styles.charCount}>
                {charCount}/{MAX_TITLE_LENGTH}
              </span>
            </div>
            <input
              ref={inputRef}
              id={inputId}
              name="pad-title"
              type="text"
              autoComplete="off"
              maxLength={MAX_TITLE_LENGTH}
              disabled={isBusy}
              aria-invalid={Boolean(metaError)}
              aria-describedby={metaError ? errorId : undefined}
              value={draftTitle}
              onChange={(event) => {
                setDraftTitle(event.target.value);
                if (metaError) setMetaError(null);
              }}
              placeholder="Airhorn Classic"
              className={styles.textInput}
            />
          </div>

          <div className={styles.field}>
            <span className={styles.label}>Play Mode</span>
            <div className={styles.modeGroup} role="group" aria-label="Playback trigger mode">
              {PLAY_MODES.map((modeOption) => {
                const selected = draftMode === modeOption;
                return (
                  <button
                    key={modeOption}
                    type="button"
                    disabled={isBusy}
                    aria-pressed={selected}
                    className={`${styles.modeBtn} ${selected ? styles.modeBtnActive : ''}`}
                    onClick={() => setDraftMode(modeOption)}
                  >
                    {PLAY_MODE_LABELS[modeOption]}
                  </button>
                );
              })}
            </div>
          </div>

          <div className={styles.field}>
            <div className={styles.labelRow}>
              <label htmlFor={gainId} className={styles.label}>
                Pad Gain Offset
              </label>
              <div className={styles.gainReadoutGroup}>
                <span className={styles.gainValue}>{formatGainDb(draftGainDb)}</span>
                {Math.abs(draftGainDb) >= 0.1 ? (
                  <button
                    type="button"
                    className={styles.resetGainBtn}
                    disabled={isBusy}
                    onClick={() => setDraftGainDb(0)}
                  >
                    0 dB
                  </button>
                ) : null}
              </div>
            </div>
            <input
              id={gainId}
              type="range"
              min={-24}
              max={12}
              step={0.5}
              disabled={isBusy}
              value={draftGainDb}
              onChange={(event) => setDraftGainDb(Number(event.target.value))}
              className={styles.gainSlider}
            />
            <span className={styles.gainMeta}>
              Auto-normalized to -14.0 LUFS (measured {pad.measured_lufs.toFixed(1)} LUFS).
            </span>
          </div>

          {metaError ? (
            <div id={errorId} className={styles.errorBanner} role="alert">
              {metaError}
            </div>
          ) : null}

          <footer className={styles.footer}>
            <button
              type="button"
              className={`${styles.deleteBtn} ${confirmDelete ? styles.deleteBtnConfirm : ''}`}
              disabled={isBusy}
              onClick={() => void handleDelete()}
            >
              {isDeleting
                ? 'Deleting…'
                : confirmDelete
                  ? 'Confirm Delete?'
                  : 'Delete Pad'}
            </button>

            <div className={styles.footerRight}>
              <button
                type="button"
                className={styles.cancelBtn}
                disabled={isBusy}
                onClick={onClose}
              >
                Cancel
              </button>
              <button type="submit" className={styles.saveBtn} disabled={isBusy}>
                {isSavingMeta ? 'Saving…' : 'Save Changes'}
              </button>
            </div>
          </footer>
        </form>
      </div>
    </div>
  );
});
