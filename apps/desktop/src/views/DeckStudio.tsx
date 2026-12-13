import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  FaderSlider,
  KlipDeckLogo,
  PLAY_MODE_LABELS,
  PadButton,
  PanicBar,
  ViewStateBanner,
  usePrefersReducedMotion,
  type BusFaderState,
  type BusMeterState,
  type DeckPadItem,
  type DeckProfile,
  type ViewPreviewState,
} from '@klipdeck/shared-ui';
import { stepDemoMeterFrame } from '../mocks/deckFixtures';
import styles from './DeckStudio.module.css';

export interface DeckStudioProps {
  profiles: DeckProfile[];
  initialFaders: BusFaderState[];
  initialMeters: BusMeterState[];
  initialPreviewState?: ViewPreviewState;
}

interface SearchHit {
  pad: DeckPadItem;
  profileName: string;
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

interface StudioMixerProps {
  initialFaders: BusFaderState[];
  activeVoicesCount: number;
  autoDuckingEnabled: boolean;
  isError: boolean;
  onToggleAutoDucking: () => void;
}

// Isolated so 20 Hz demo meter frames never re-render the pad grid
const StudioMixer = memo(function StudioMixer({
  initialFaders,
  activeVoicesCount,
  autoDuckingEnabled,
  isError,
  onToggleAutoDucking,
}: StudioMixerProps) {
  const [faders, setFaders] = useState<BusFaderState[]>(initialFaders);
  const tickRef = useRef(0);

  useEffect(() => {
    const id = window.setInterval(() => {
      tickRef.current += 1;
      setFaders((prev) => stepDemoMeterFrame(prev, activeVoicesCount, isError, tickRef.current));
    }, 50);
    return () => window.clearInterval(id);
  }, [activeVoicesCount, isError]);

  const handleChangeFader = useCallback((id: string, nextDb: number) => {
    setFaders((prev) => prev.map((f) => (f.id === id ? { ...f, gainDb: nextDb } : f)));
  }, []);

  const handleToggleMute = useCallback((id: string) => {
    setFaders((prev) => prev.map((f) => (f.id === id ? { ...f, muted: !f.muted } : f)));
  }, []);

  const handleToggleSolo = useCallback((id: string) => {
    setFaders((prev) => prev.map((f) => (f.id === id ? { ...f, solo: !f.solo } : f)));
  }, []);

  return (
    <aside className={styles.mixerColumn} aria-label="3-bus audio mixer console">
      <div className={styles.mixerHeader}>
        <h2 className={styles.mixerTitle}>Studio Mixer</h2>
        <button
          type="button"
          className={`${styles.duckingToggle} ${autoDuckingEnabled ? styles.duckingActive : ''}`}
          aria-pressed={autoDuckingEnabled}
          onClick={onToggleAutoDucking}
        >
          Auto-Duck <span className={styles.monoNum}>-10 dB</span>:{' '}
          {autoDuckingEnabled ? 'ON' : 'OFF'}
        </button>
      </div>

      <div className={styles.faderBank}>
        {faders.map((fader) => (
          <FaderSlider
            key={fader.id}
            id={fader.id}
            label={fader.label}
            gainDb={fader.gainDb}
            muted={fader.muted}
            solo={fader.solo}
            accent={fader.accent}
            peakDbL={isError ? -60 : fader.peakDbL}
            peakDbR={isError ? -60 : fader.peakDbR}
            channels={fader.channels}
            onChangeGainDb={handleChangeFader}
            onToggleMute={handleToggleMute}
            onToggleSolo={handleToggleSolo}
          />
        ))}
      </div>

      <div className={styles.safetyStrip}>
        <span className={styles.safetyText}>Bus 1 Sidetone Muted</span>
        <span className={styles.safetyLimiter}>
          Limiter <span className={styles.monoNum}>-1.0 dBTP</span>
        </span>
      </div>
    </aside>
  );
});

export function DeckStudio({
  profiles,
  initialFaders,
  initialMeters: _initialMeters,
  initialPreviewState = 'default',
}: DeckStudioProps) {
  void _initialMeters;
  const prefersReducedMotion = usePrefersReducedMotion();
  const [previewState, setPreviewState] = useState<ViewPreviewState>(initialPreviewState);
  const [profileState, setProfileState] = useState<DeckProfile[]>(profiles);
  const [activeProfileId, setActiveProfileId] = useState<string>(profiles[0]?.id ?? '');
  const [busFilter, setBusFilter] = useState<'all' | 'ambience' | 'sfx'>('all');
  const [panicFadingIds, setPanicFadingIds] = useState<Record<string, boolean>>({});
  const [searchPhase, setSearchPhase] = useState<'closed' | 'open' | 'closing'>('closed');
  const [isQrOpen, setIsQrOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [selectedSearchIndex, setSelectedSearchIndex] = useState(0);

  const searchInputRef = useRef<HTMLInputElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const resultRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const panicTimerRef = useRef<number | null>(null);
  const searchCloseTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (panicTimerRef.current !== null) window.clearTimeout(panicTimerRef.current);
      if (searchCloseTimerRef.current !== null) window.clearTimeout(searchCloseTimerRef.current);
    };
  }, []);

  const activeProfile = useMemo(
    () => profileState.find((profile) => profile.id === activeProfileId) ?? profileState[0],
    [activeProfileId, profileState],
  );

  const activeVoicesCount = useMemo(
    () =>
      profileState.reduce(
        (count, profile) => count + profile.pads.filter((pad) => pad.isPlaying).length,
        0,
      ),
    [profileState],
  );

  const filteredPads = useMemo(() => {
    if (!activeProfile) return [];
    if (busFilter === 'all') return activeProfile.pads;
    return activeProfile.pads.filter((pad) => pad.bus === busFilter);
  }, [activeProfile, busFilter]);

  const searchHits = useMemo<SearchHit[]>(() => {
    const q = searchQuery.trim();
    const hits: SearchHit[] = [];
    for (const profile of profileState) {
      for (const pad of profile.pads) {
        const modeLabel = PLAY_MODE_LABELS[pad.mode];
        const haystack = `${pad.title} ${pad.tags.join(' ')} ${pad.mode} ${modeLabel} ${profile.name} ${pad.hotkey ?? ''}`;
        const score = q ? fuzzyScore(q, haystack) : pad.isPlaying ? 120 : 10;
        if (score > 0) {
          hits.push({ pad, profileName: profile.name, score });
        }
      }
    }
    hits.sort((a, b) => b.score - a.score);
    return hits.slice(0, 12);
  }, [profileState, searchQuery]);

  const closeSearchModal = useCallback(() => {
    if (searchPhase === 'closed') return;
    if (prefersReducedMotion) {
      setSearchPhase('closed');
      requestAnimationFrame(() => previousFocusRef.current?.focus());
      return;
    }
    setSearchPhase('closing');
    if (searchCloseTimerRef.current !== null) {
      window.clearTimeout(searchCloseTimerRef.current);
    }
    searchCloseTimerRef.current = window.setTimeout(() => {
      setSearchPhase('closed');
      requestAnimationFrame(() => previousFocusRef.current?.focus());
    }, 120);
  }, [prefersReducedMotion, searchPhase]);

  const closeQrModal = useCallback(() => {
    setIsQrOpen(false);
    requestAnimationFrame(() => {
      previousFocusRef.current?.focus();
    });
  }, []);

  const openSearchModal = useCallback(() => {
    if (searchCloseTimerRef.current !== null) {
      window.clearTimeout(searchCloseTimerRef.current);
    }
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsQrOpen(false);
    setSearchQuery('');
    setSelectedSearchIndex(0);
    setSearchPhase('open');
  }, []);

  const openQrModal = useCallback(() => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setSearchPhase('closed');
    setIsQrOpen(true);
  }, []);

  const handlePanicStop = useCallback(() => {
    const fadingMap: Record<string, boolean> = {};
    setProfileState((prev) =>
      prev.map((profile) => ({
        ...profile,
        pads: profile.pads.map((pad) => {
          if (pad.isPlaying) {
            fadingMap[pad.id] = true;
          }
          return { ...pad, isPlaying: false, progress: 0, startedAtMs: undefined };
        }),
      })),
    );

    if (!prefersReducedMotion && Object.keys(fadingMap).length > 0) {
      setPanicFadingIds(fadingMap);
      if (panicTimerRef.current !== null) {
        window.clearTimeout(panicTimerRef.current);
      }
      panicTimerRef.current = window.setTimeout(() => {
        setPanicFadingIds({});
      }, 150);
    } else {
      setPanicFadingIds({});
    }
  }, [prefersReducedMotion]);

  const handleTriggerPad = useCallback((padId: string) => {
    const now = performance.now();
    setPanicFadingIds((prev) => {
      if (!prev[padId]) return prev;
      const next = { ...prev };
      delete next[padId];
      return next;
    });

    setProfileState((prev) => {
      let targetChoke: string | undefined;
      let targetProfileId = '';
      for (const profile of prev) {
        const match = profile.pads.find((p) => p.id === padId);
        if (match) {
          targetChoke = match.chokeGroup;
          targetProfileId = profile.id;
          break;
        }
      }

      return prev.map((profile) => {
        if (profile.id !== targetProfileId) return profile;
        return {
          ...profile,
          pads: profile.pads.map((pad) => {
            if (pad.id === padId) {
              if ((pad.mode === 'Toggle' || pad.mode === 'Loop') && pad.isPlaying) {
                return { ...pad, isPlaying: false, progress: 0, startedAtMs: undefined };
              }
              return {
                ...pad,
                isPlaying: true,
                progress: 0,
                startedAtMs: now,
                triggerNonce: (pad.triggerNonce ?? 0) + 1,
              };
            }
            if (targetChoke && pad.chokeGroup === targetChoke && pad.isPlaying) {
              return { ...pad, isPlaying: false, progress: 0, startedAtMs: undefined };
            }
            return pad;
          }),
        };
      });
    });
  }, []);

  const handleReleasePad = useCallback((padId: string) => {
    setProfileState((prev) =>
      prev.map((profile) => ({
        ...profile,
        pads: profile.pads.map((pad) =>
          pad.id === padId && pad.mode === 'Hold'
            ? { ...pad, isPlaying: false, progress: 0, startedAtMs: undefined }
            : pad,
        ),
      })),
    );
  }, []);

  const handlePlaybackComplete = useCallback((padId: string) => {
    setProfileState((prev) =>
      prev.map((profile) => ({
        ...profile,
        pads: profile.pads.map((pad) =>
          pad.id === padId
            ? { ...pad, isPlaying: false, progress: 0, startedAtMs: undefined }
            : pad,
        ),
      })),
    );
  }, []);

  const handleToggleAutoDucking = useCallback(() => {
    setProfileState((prev) =>
      prev.map((profile) =>
        profile.id === activeProfile?.id
          ? { ...profile, autoDuckingEnabled: !profile.autoDuckingEnabled }
          : profile,
      ),
    );
  }, [activeProfile?.id]);

  useEffect(() => {
    const onGlobalKeyDown = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        if (searchPhase === 'open') {
          closeSearchModal();
        } else {
          openSearchModal();
        }
        return;
      }
      if (event.key === 'Escape' && event.shiftKey) {
        event.preventDefault();
        handlePanicStop();
        return;
      }
      if (event.key === 'Escape') {
        if (searchPhase === 'open') {
          event.preventDefault();
          closeSearchModal();
        } else if (isQrOpen) {
          event.preventDefault();
          closeQrModal();
        }
      }
    };
    window.addEventListener('keydown', onGlobalKeyDown);
    return () => window.removeEventListener('keydown', onGlobalKeyDown);
  }, [closeQrModal, closeSearchModal, handlePanicStop, isQrOpen, openSearchModal, searchPhase]);

  useEffect(() => {
    if (searchPhase === 'open') {
      requestAnimationFrame(() => searchInputRef.current?.focus());
    }
  }, [searchPhase]);

  useEffect(() => {
    if (searchPhase === 'open' && resultRefs.current[selectedSearchIndex]) {
      resultRefs.current[selectedSearchIndex]?.scrollIntoView({ block: 'nearest' });
    }
  }, [searchPhase, selectedSearchIndex]);

  const handleSearchKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      setSelectedSearchIndex((prev) =>
        searchHits.length === 0 ? 0 : (prev + 1) % searchHits.length,
      );
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      setSelectedSearchIndex((prev) =>
        searchHits.length === 0 ? 0 : (prev - 1 + searchHits.length) % searchHits.length,
      );
    } else if (event.key === 'Enter' && searchHits[selectedSearchIndex]) {
      event.preventDefault();
      const hit = searchHits[selectedSearchIndex];
      setActiveProfileId(hit.pad.profileId);
      handleTriggerPad(hit.pad.id);
      closeSearchModal();
    }
  };

  const activeDescendantId = searchHits[selectedSearchIndex]
    ? `quick-search-opt-${searchHits[selectedSearchIndex].pad.id}`
    : undefined;

  const healthTooltip =
    previewState === 'error'
      ? 'PipeWire Watchdog >500ms • Switched to Silent Clock'
      : 'PipeWire Ready • RNNoise ON • 48 kHz Stereo';

  return (
    <div className={styles.shell}>
      <header className={styles.topBar}>
        <div className={styles.brandCluster}>
          <div className={styles.brandBadge}>
            <KlipDeckLogo size={28} />
            <span className={styles.brandTitle}>KLIPDECK</span>
          </div>

          <nav className={styles.profileSwitcher} aria-label="Soundboard profiles">
            {profileState.map((profile) => {
              const selected = profile.id === activeProfile?.id;
              return (
                <button
                  key={profile.id}
                  type="button"
                  className={`${styles.profilePill} ${selected ? styles.profilePillActive : ''}`}
                  aria-pressed={selected}
                  onClick={() => setActiveProfileId(profile.id)}
                >
                  {profile.name}
                </button>
              );
            })}
          </nav>
        </div>

        <div className={styles.topActions}>
          <button type="button" className={styles.searchTrigger} onClick={openSearchModal}>
            <span>Search pads</span>
            <kbd className={styles.kbd}>Ctrl+K</kbd>
          </button>

          <div
            className={`${styles.healthPill} ${previewState === 'error' ? styles.healthPillError : ''}`}
            role="status"
            title={healthTooltip}
            aria-label={healthTooltip}
          >
            <span
              className={`${styles.healthDot} ${previewState === 'error' ? styles.healthDotError : ''}`}
              aria-hidden="true"
            />
            <span>{previewState === 'error' ? 'Audio Stalled' : 'Audio OK'}</span>
          </div>

          <button type="button" className={styles.qrButton} onClick={openQrModal}>
            Pair Phone QR
          </button>
        </div>
      </header>

      <main className={styles.workspace}>
        <section className={styles.deckColumn} aria-label="Soundboard pad grid">
          <div className={styles.boardHeader}>
            <h1 className={styles.boardTitle}>{activeProfile?.name ?? 'Soundboard'}</h1>

            <div className={styles.filterTabs} role="group" aria-label="Filter pads by audio bus">
              {(['all', 'ambience', 'sfx'] as const).map((filter) => (
                <button
                  key={filter}
                  type="button"
                  className={`${styles.filterTab} ${busFilter === filter ? styles.filterTabActive : ''}`}
                  aria-pressed={busFilter === filter}
                  onClick={() => setBusFilter(filter)}
                >
                  {filter === 'all'
                    ? 'All Buses'
                    : filter === 'ambience'
                      ? 'Bus 2 Ambience'
                      : 'Bus 3 SFX'}
                </button>
              ))}
            </div>
          </div>

          {previewState !== 'default' ? (
            <ViewStateBanner
              state={previewState}
              onPrimaryAction={() => setPreviewState('default')}
              onSecondaryAction={() => setPreviewState('default')}
            />
          ) : (
            <div className={styles.padGrid}>
              {filteredPads.map((pad) => (
                <PadButton
                  key={pad.id}
                  id={pad.id}
                  title={pad.title}
                  mode={pad.mode}
                  bus={pad.bus}
                  category={pad.category}
                  lufs={pad.lufs}
                  durationSec={pad.durationSec}
                  peaks={pad.peaks}
                  hotkey={pad.hotkey}
                  chokeGroup={pad.chokeGroup}
                  isPlaying={pad.isPlaying}
                  progress={pad.progress}
                  startedAtMs={pad.startedAtMs}
                  triggerNonce={pad.triggerNonce}
                  panicFading={Boolean(panicFadingIds[pad.id])}
                  onTrigger={handleTriggerPad}
                  onRelease={handleReleasePad}
                  onPlaybackComplete={handlePlaybackComplete}
                />
              ))}
            </div>
          )}
        </section>

        <StudioMixer
          initialFaders={initialFaders}
          activeVoicesCount={activeVoicesCount}
          autoDuckingEnabled={activeProfile?.autoDuckingEnabled ?? false}
          isError={previewState === 'error'}
          onToggleAutoDucking={handleToggleAutoDucking}
        />
      </main>

      <PanicBar
        activeVoices={activeVoicesCount}
        shortcutHint="SHIFT+ESC"
        onPanicStop={handlePanicStop}
      />

      {searchPhase !== 'closed' ? (
        <div
          className={`${styles.modalBackdrop} ${searchPhase === 'closing' ? styles.backdropClosing : ''}`}
          role="presentation"
          onClick={closeSearchModal}
        >
          <div
            className={`${styles.searchModal} ${searchPhase === 'closing' ? styles.searchModalClosing : ''}`}
            role="dialog"
            aria-modal="true"
            aria-label="Quick-search sound pads"
            onClick={(event) => event.stopPropagation()}
          >
            <div className={styles.searchInputRow}>
              <input
                ref={searchInputRef}
                type="search"
                role="combobox"
                aria-expanded="true"
                aria-controls="quick-search-listbox"
                aria-activedescendant={activeDescendantId}
                className={styles.searchInput}
                value={searchQuery}
                onChange={(event) => {
                  setSearchQuery(event.target.value);
                  setSelectedSearchIndex(0);
                }}
                onKeyDown={handleSearchKeyDown}
                placeholder="Search pads by title, tag, or mode"
                aria-label="Search pads across all profiles"
              />
              <kbd className={styles.kbd}>ESC</kbd>
            </div>

            <div
              id="quick-search-listbox"
              className={styles.searchResults}
              role="listbox"
              aria-label="Matching pads"
            >
              {searchHits.length === 0 ? (
                <div className={styles.searchEmpty}>No matching pads found for “{searchQuery}”.</div>
              ) : (
                searchHits.map((hit, index) => {
                  const selected = index === selectedSearchIndex;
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
                      className={`${styles.searchItem} ${selected ? styles.searchItemSelected : ''}`}
                      onClick={() => {
                        setActiveProfileId(hit.pad.profileId);
                        handleTriggerPad(hit.pad.id);
                        closeSearchModal();
                      }}
                    >
                      <div className={styles.searchItemMain}>
                        <span className={styles.searchItemTitle}>{hit.pad.title}</span>
                        <span className={styles.searchItemMeta}>
                          <span>{hit.profileName}</span>
                          <span className={styles.searchBadge}>{PLAY_MODE_LABELS[hit.pad.mode]}</span>
                          <span>{hit.pad.tags.slice(0, 3).join(', ')}</span>
                        </span>
                      </div>
                      <span className={styles.searchItemTelemetry}>
                        <span>{hit.pad.hotkey ?? '—'}</span>
                        <span className={styles.monoNum}>{hit.pad.durationSec.toFixed(1)}s</span>
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          </div>
        </div>
      ) : null}

      {isQrOpen ? (
        <div className={styles.modalBackdrop} role="presentation" onClick={closeQrModal}>
          <div
            className={styles.qrModal}
            role="dialog"
            aria-modal="true"
            aria-label="Pair mobile PWA remote"
            onClick={(event) => event.stopPropagation()}
          >
            <div className={styles.qrHeader}>
              <h2 className={styles.qrTitle}>Pair Phone Remote (Zero-Install PWA)</h2>
              <button type="button" className={styles.closeModalBtn} onClick={closeQrModal}>
                Close
              </button>
            </div>
            <p className={styles.qrCopy}>
              Scan from your phone browser on the same Wi-Fi, or tether via USB to bypass strict
              LAN firewalls with &lt;2 ms latency.
            </p>
            <div className={styles.qrCard}>
              <div className={styles.qrMatrix} aria-hidden="true">
                <div className={styles.qrCorner} />
                <div className={styles.qrCorner} />
                <div className={styles.qrCenterBadge}>QR</div>
                <div className={styles.qrCorner} />
              </div>
              <div className={styles.qrDetails}>
                <span className={styles.qrEndpointLabel}>LAN Session URL (Ephemeral Token)</span>
                <code className={styles.qrCode}>http://192.168.1.42:47821/#pair-preview</code>
                <span className={styles.qrEndpointLabel}>Android USB ADB Reverse Fallback</span>
                <code className={styles.qrCode}>adb reverse tcp:47821 tcp:47821</code>
              </div>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
