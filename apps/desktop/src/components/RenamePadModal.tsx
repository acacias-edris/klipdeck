import { memo, useEffect, useId, useMemo, useRef, useState, type FormEvent } from 'react';
import type { SoundPad } from '@klipdeck/shared-ui';
import { formatIpcError, isTauriRuntime, renamePad } from '../api/tauriClient';
import type { PreviewMode } from '../types/ipc';
import styles from './RenamePadModal.module.css';

export interface RenamePadModalProps {
  pad: SoundPad | null;
  previewMode?: PreviewMode | null;
  onRenamed: (pad: SoundPad) => void;
  onClose: () => void;
}

const MAX_TITLE_LENGTH = 120;

function extractDisplayFileName(filePath: string): string {
  const base = filePath.split(/[\\/]/).pop() ?? filePath;
  const withoutPadPrefix = base.replace(/^pad-[0-9a-f]+-\d+_/i, '');
  return withoutPadPrefix.replace(/^upload-[0-9a-f]+-\d+_/i, '');
}

export const RenamePadModal = memo(function RenamePadModal({
  pad,
  previewMode = null,
  onRenamed,
  onClose,
}: RenamePadModalProps) {
  const titleId = useId();
  const inputId = useId();
  const inputRef = useRef<HTMLInputElement>(null);

  const [draftTitle, setDraftTitle] = useState('');
  const [isSaving, setIsSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (!pad) return;
    setDraftTitle(pad.title);
    setErrorMsg(null);
    setIsSaving(false);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  }, [pad]);

  const sourceFileName = useMemo(
    () => (pad ? extractDisplayFileName(pad.file_path) : ''),
    [pad],
  );

  if (!pad) return null;

  const trimmed = draftTitle.trim();
  const charCount = trimmed.length;
  const isTooLong = charCount > MAX_TITLE_LENGTH;
  const isUnchanged = trimmed === pad.title;

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (isSaving) return;

    if (!trimmed) {
      setErrorMsg('Clip name cannot be empty.');
      inputRef.current?.focus();
      return;
    }
    if (isTooLong) {
      setErrorMsg(`Clip name must be ${MAX_TITLE_LENGTH} characters or fewer.`);
      inputRef.current?.focus();
      return;
    }
    if (isUnchanged) {
      onClose();
      return;
    }

    if (previewMode || !isTauriRuntime()) {
      onRenamed({ ...pad, title: trimmed });
      onClose();
      return;
    }

    setIsSaving(true);
    setErrorMsg(null);
    try {
      const updated = await renamePad(pad.id, trimmed);
      onRenamed(updated);
      onClose();
    } catch (err) {
      setErrorMsg(formatIpcError(err));
    } finally {
      setIsSaving(false);
    }
  };

  return (
    <div
      className={styles.backdrop}
      role="presentation"
      onClick={(event) => {
        if (event.target === event.currentTarget && !isSaving) {
          onClose();
        }
      }}
    >
      <div
        className={styles.modal}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
      >
        <header className={styles.header}>
          <div className={styles.titleGroup}>
            <span className={styles.eyebrow}>Pad Label</span>
            <h2 id={titleId} className={styles.title}>
              Rename Uploaded Clip
            </h2>
          </div>
          <button
            type="button"
            className={styles.closeBtn}
            disabled={isSaving}
            onClick={onClose}
          >
            Close
          </button>
        </header>

        {sourceFileName ? (
          <div className={styles.fileMeta}>
            <span className={styles.fileMetaLabel}>Source File</span>
            <span className={styles.fileMetaValue}>{sourceFileName}</span>
          </div>
        ) : null}

        <form className={styles.form} onSubmit={(e) => void handleSubmit(e)}>
          <div className={styles.field}>
            <div className={styles.labelRow}>
              <label htmlFor={inputId} className={styles.label}>
                Clip Name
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
              disabled={isSaving}
              value={draftTitle}
              onChange={(event) => {
                setDraftTitle(event.target.value);
                if (errorMsg) setErrorMsg(null);
              }}
              placeholder="Enter clip name…"
              className={styles.textInput}
            />
          </div>

          {errorMsg ? (
            <div className={styles.errorBanner} role="alert">
              {errorMsg}
            </div>
          ) : null}

          <div className={styles.actions}>
            <button
              type="button"
              className={styles.cancelBtn}
              disabled={isSaving}
              onClick={onClose}
            >
              Cancel
            </button>
            <button
              type="submit"
              className={styles.saveBtn}
              disabled={isSaving || !trimmed || isTooLong}
            >
              {isSaving ? 'Saving…' : 'Save Name'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
});
