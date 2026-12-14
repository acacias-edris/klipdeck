import { memo, useEffect, useMemo, useRef, useState } from 'react';
import {
  PLAY_MODE_LABELS,
  type BoardProfile,
  type SoundPad,
} from '@klipdeck/shared-ui';
import { useModalFocusTrap } from '../utils/a11y';
import styles from './QuickSearchPalette.module.css';

export interface QuickSearchPaletteProps {
  isOpen: boolean;
  profiles: BoardProfile[];
  activePadIds: Record<string, boolean>;
  onSelectPad: (profileId: string, boardId: string, padId: string) => void;
  onClose: () => void;
}

interface SearchHit {
  pad: SoundPad;
  profileId: string;
  profileName: string;
  boardId: string;
  boardName: string;
  isPlaying: boolean;
  score: number;
}

function fuzzyScore(query: string, candidate: string): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const text = candidate.toLowerCase();
  const exactIdx = text.indexOf(q);
  if (exactIdx !== -1) {
    return 100 - exactIdx;
  }
  let qIdx = 0;
  let score = 0;
  let streak = 0;
  for (let i = 0; i < text.length && qIdx < q.length; i += 1) {
    if (text[i] === q[qIdx]) {
      qIdx += 1;
      streak += 1;
      score += 4 + streak * 2;
    } else {
      streak = 0;
    }
  }
  return qIdx === q.length ? score : 0;
}

function formatDuration(durationMs: number): string {
  const seconds = Math.max(0, durationMs / 1000);
  if (seconds >= 60) {
    const mins = Math.floor(seconds / 60);
    const secs = Math.floor(seconds % 60);
    return `${mins}:${secs.toString().padStart(2, '0')}`;
  }
  return `${seconds.toFixed(1)}s`;
}

export const QuickSearchPalette = memo(function QuickSearchPalette({
  isOpen,
  profiles,
  activePadIds,
  onSelectPad,
  onClose,
}: QuickSearchPaletteProps) {
  const [searchQuery, setSearchQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const modalRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const resultRefs = useRef<(HTMLButtonElement | null)[]>([]);

  useModalFocusTrap(isOpen, modalRef, inputRef);

  const totalPads = useMemo(
    () =>
      profiles.reduce(
        (sum, profile) =>
          sum + profile.boards.reduce((bSum, board) => bSum + board.pads.length, 0),
        0,
      ),
    [profiles],
  );

  const hits = useMemo<SearchHit[]>(() => {
    if (!isOpen) return [];
    const q = searchQuery.trim();
    const list: SearchHit[] = [];
    for (const profile of profiles) {
      for (const board of profile.boards) {
        for (const pad of board.pads) {
          const isPlaying = Boolean(activePadIds[pad.id]);
          const modeLabel = PLAY_MODE_LABELS[pad.mode];
          const haystack = `${pad.title} ${pad.tags.join(' ')} ${pad.mode} ${modeLabel} ${profile.name} ${board.name} ${pad.hotkey ?? ''}`;
          const score = q ? fuzzyScore(q, haystack) : isPlaying ? 120 : 10;
          if (score > 0) {
            list.push({
              pad,
              profileId: profile.id,
              profileName: profile.name,
              boardId: board.id,
              boardName: board.name,
              isPlaying,
              score,
            });
          }
        }
      }
    }
    list.sort((a, b) => b.score - a.score);
    return list.slice(0, 14);
  }, [activePadIds, isOpen, profiles, searchQuery]);

  useEffect(() => {
    if (!isOpen) return;
    setSearchQuery('');
    setSelectedIndex(0);
  }, [isOpen]);

  useEffect(() => {
    if (isOpen && resultRefs.current[selectedIndex]) {
      resultRefs.current[selectedIndex]?.scrollIntoView({ block: 'nearest' });
    }
  }, [isOpen, selectedIndex]);

  if (!isOpen) return null;

  const clampedIndex = hits.length === 0 ? 0 : Math.min(selectedIndex, hits.length - 1);
  const activeDescendantId = hits[clampedIndex]
    ? `quick-search-opt-${hits[clampedIndex].pad.id}`
    : undefined;

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      setSelectedIndex((prev) => (hits.length === 0 ? 0 : (prev + 1) % hits.length));
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      setSelectedIndex((prev) =>
        hits.length === 0 ? 0 : (prev - 1 + hits.length) % hits.length,
      );
    } else if (event.key === 'Enter' && hits[clampedIndex]) {
      event.preventDefault();
      const hit = hits[clampedIndex];
      onSelectPad(hit.profileId, hit.boardId, hit.pad.id);
      onClose();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      onClose();
    }
  };

  return (
    <div className={styles.backdrop} role="presentation" onClick={onClose}>
      <div
        ref={modalRef}
        className={styles.modal}
        role="dialog"
        aria-modal="true"
        aria-label="Quick-search sound pads"
        onClick={(event) => event.stopPropagation()}
      >
        <div className={styles.inputRow}>
          <input
            ref={inputRef}
            name="quick-search-pads"
            type="search"
            autoComplete="off"
            spellCheck={false}
            role="combobox"
            aria-expanded="true"
            aria-controls="quick-search-listbox"
            aria-activedescendant={activeDescendantId}
            aria-label="Search pads across all profiles and boards"
            className={styles.input}
            value={searchQuery}
            onChange={(event) => {
              setSearchQuery(event.target.value);
              setSelectedIndex(0);
            }}
            onKeyDown={handleKeyDown}
            placeholder="Search pads by title, tag, or mode…"
          />
          <button
            type="button"
            className={styles.escBtn}
            onClick={onClose}
            aria-label="Close quick search"
          >
            <kbd className={styles.kbd}>ESC</kbd>
          </button>
        </div>

        <div
          id="quick-search-listbox"
          className={styles.results}
          role="listbox"
          aria-label="Matching sound pads"
        >
          {totalPads === 0 ? (
            <div className={styles.emptyState}>
              <p className={styles.emptyText}>
                No pads loaded yet. Drop audio clips or import a <code>.klipdeck</code> pack to
                search them here.
              </p>
            </div>
          ) : hits.length === 0 ? (
            <div className={styles.emptyState}>
              <p className={styles.emptyText}>No matching pads for “{searchQuery}”.</p>
              <button
                type="button"
                className={styles.clearBtn}
                onClick={() => {
                  setSearchQuery('');
                  setSelectedIndex(0);
                  inputRef.current?.focus();
                }}
              >
                Clear search
              </button>
            </div>
          ) : (
            hits.map((hit, index) => {
              const selected = index === clampedIndex;
              return (
                <button
                  key={hit.pad.id}
                  id={`quick-search-opt-${hit.pad.id}`}
                  ref={(el) => {
                    resultRefs.current[index] = el;
                  }}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  title={hit.pad.title}
                  className={`${styles.item} ${selected ? styles.itemSelected : ''}`}
                  onClick={() => {
                    onSelectPad(hit.profileId, hit.boardId, hit.pad.id);
                    onClose();
                  }}
                >
                  <div className={styles.itemMain}>
                    <span className={styles.itemTitle}>
                      {hit.isPlaying ? (
                        <span className={styles.playingDot} aria-label="Playing" />
                      ) : null}
                      <span className={styles.itemTitleText}>{hit.pad.title}</span>
                    </span>
                    <span className={styles.itemMeta}>
                      <span className={styles.itemPath}>
                        {hit.profileName} · {hit.boardName}
                      </span>
                      <span
                        className={`${styles.badge} ${
                          hit.pad.bus === 'ambience' ? styles.badgeAmbience : ''
                        }`}
                      >
                        {PLAY_MODE_LABELS[hit.pad.mode]}
                      </span>
                      {hit.pad.tags.length > 0 ? (
                        <span className={styles.itemTags}>
                          {hit.pad.tags.slice(0, 3).join(', ')}
                        </span>
                      ) : null}
                    </span>
                  </div>
                  <span className={styles.itemTelemetry}>
                    <span className={styles.monoNum}>{hit.pad.hotkey ?? '—'}</span>
                    <span className={styles.monoNum}>{formatDuration(hit.pad.duration_ms)}</span>
                  </span>
                </button>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
});
