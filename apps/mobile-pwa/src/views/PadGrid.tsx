import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  FaderSlider,
  PadButton,
  PanicBar,
  ViewStateBanner,
  usePrefersReducedMotion,
  type BusFaderState,
  type BusMeterState,
  type DeckProfile,
  type ViewPreviewState,
} from '@klipdeck/shared-ui';
import { stepDemoMeterFrame } from '../../../desktop/src/mocks/deckFixtures';
import styles from './PadGrid.module.css';

export interface PadGridProps {
  profiles: DeckProfile[];
  initialFaders: BusFaderState[];
  initialMeters: BusMeterState[];
  initialPreviewState?: ViewPreviewState;
  disableEffectsOnOledDim?: boolean;
}

interface MobileMixerSheetProps {
  initialFaders: BusFaderState[];
  activeVoicesCount: number;
  isError: boolean;
}

const MobileMixerSheet = memo(function MobileMixerSheet({
  initialFaders,
  activeVoicesCount,
  isError,
}: MobileMixerSheetProps) {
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

  return (
    <div className={styles.mixerSheet}>
      <div className={styles.mobileFaderBank}>
        {faders.map((fader) => (
          <FaderSlider
            key={fader.id}
            id={fader.id}
            label={fader.label}
            gainDb={fader.gainDb}
            muted={fader.muted}
            showSolo={false}
            accent={fader.accent}
            compact
            peakDbL={isError ? -60 : fader.peakDbL}
            peakDbR={isError ? -60 : fader.peakDbR}
            channels={fader.channels}
            onChangeGainDb={handleChangeFader}
            onToggleMute={handleToggleMute}
          />
        ))}
      </div>
    </div>
  );
});

export function PadGrid({
  profiles,
  initialFaders,
  initialMeters: _initialMeters,
  initialPreviewState = 'default',
  disableEffectsOnOledDim = false,
}: PadGridProps) {
  void _initialMeters;
  const prefersReducedMotion = usePrefersReducedMotion();
  const [previewState, setPreviewState] = useState<ViewPreviewState>(initialPreviewState);
  const [profileState, setProfileState] = useState<DeckProfile[]>(profiles);
  const [activeProfileId, setActiveProfileId] = useState<string>(profiles[0]?.id ?? '');
  const [busFilter, setBusFilter] = useState<'all' | 'ambience' | 'sfx'>('all');
  const [oledDim, setOledDim] = useState(false);
  const [mixerOpen, setMixerOpen] = useState(false);
  const [clipBannerOpen, setClipBannerOpen] = useState(false);
  const [panicFadingIds, setPanicFadingIds] = useState<Record<string, boolean>>({});
  const panicTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (panicTimerRef.current !== null) window.clearTimeout(panicTimerRef.current);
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

  const hasLoneTrailingPad = filteredPads.length % 3 === 1;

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

  return (
    <div className={`${styles.phoneShell} ${oledDim ? styles.oledDimShell : ''}`}>
      <header className={styles.statusBar}>
        <div
          className={`${styles.connPill} ${previewState === 'error' ? styles.connPillError : ''}`}
          role="status"
        >
          <span
            className={`${styles.connDot} ${previewState === 'error' ? styles.connDotError : ''}`}
            aria-hidden="true"
          />
          <span className={styles.connText}>
            {previewState === 'error' ? (
              'LAN Reconnecting…'
            ) : (
              <>
                LAN Connected <span className={styles.monoNum}>12ms</span>
              </>
            )}
          </span>
        </div>

        <button
          type="button"
          className={`${styles.dimToggle} ${oledDim ? styles.dimToggleActive : ''}`}
          aria-pressed={oledDim}
          onClick={() => setOledDim((prev) => !prev)}
        >
          OLED Dim: {oledDim ? 'ON' : 'OFF'}
        </button>
      </header>

      <div className={styles.controlsHeader}>
        <nav className={styles.boardScroller} aria-label="Soundboard profiles">
          {profileState.map((profile) => {
            const active = profile.id === activeProfile?.id;
            return (
              <button
                key={profile.id}
                type="button"
                className={`${styles.boardPill} ${active ? styles.boardPillActive : ''}`}
                aria-pressed={active}
                onClick={() => setActiveProfileId(profile.id)}
              >
                {profile.name}
              </button>
            );
          })}
        </nav>

        <div className={styles.busChips} role="group" aria-label="Filter pads by bus">
          {(['all', 'ambience', 'sfx'] as const).map((filter) => (
            <button
              key={filter}
              type="button"
              className={`${styles.busChip} ${busFilter === filter ? styles.busChipActive : ''}`}
              aria-pressed={busFilter === filter}
              onClick={() => setBusFilter(filter)}
            >
              {filter === 'all' ? 'ALL' : filter === 'ambience' ? 'AMBIENCE' : 'SFX'}
            </button>
          ))}
        </div>

        {clipBannerOpen ? (
          <div className={styles.clipPreviewBanner} role="status">
            <span className={styles.clipBannerTitle}>
              <span className={styles.monoNum}>30s</span> Loopback Buffered,{' '}
              <span className={styles.monoNum}>10.0s</span> Ready
            </span>
            <button
              type="button"
              className={styles.clipDismissBtn}
              onClick={() => setClipBannerOpen(false)}
            >
              Dismiss
            </button>
          </div>
        ) : null}
      </div>

      <main className={styles.gridScroll}>
        {previewState !== 'default' ? (
          <ViewStateBanner
            state={previewState}
            compact
            title={
              previewState === 'error'
                ? 'Desktop WebSocket Link Interrupted'
                : previewState === 'empty'
                  ? 'No Pads on This Mobile Board'
                  : undefined
            }
            description={
              previewState === 'error'
                ? 'Ensure phone and PC share Wi-Fi or run adb reverse tcp:47821 tcp:47821 over USB.'
                : previewState === 'empty'
                  ? 'Add audio clips on KlipDeck Desktop or switch to an active profile above.'
                  : undefined
            }
            primaryActionLabel={previewState === 'error' ? 'Reconnect Socket' : 'Load Demo Board'}
            secondaryActionLabel={previewState === 'error' ? 'USB ADB Guide' : undefined}
            onPrimaryAction={() => setPreviewState('default')}
            onSecondaryAction={() => setPreviewState('default')}
          />
        ) : (
          <div className={styles.padGrid}>
            {filteredPads.map((pad, idx) => (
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
                isPlaying={pad.isPlaying}
                progress={pad.progress}
                startedAtMs={pad.startedAtMs}
                triggerNonce={pad.triggerNonce}
                panicFading={Boolean(panicFadingIds[pad.id])}
                compact
                oledDim={oledDim}
                disableAnimationsOnOledDim={disableEffectsOnOledDim}
                fullWidthMobile={hasLoneTrailingPad && idx === filteredPads.length - 1}
                onTrigger={handleTriggerPad}
                onRelease={handleReleasePad}
                onPlaybackComplete={handlePlaybackComplete}
              />
            ))}
          </div>
        )}
      </main>

      <section className={styles.bottomDock} aria-label="Touch mixer, clipper, and panic controls">
        {mixerOpen ? (
          <MobileMixerSheet
            initialFaders={initialFaders}
            activeVoicesCount={activeVoicesCount}
            isError={previewState === 'error'}
          />
        ) : null}

        <div className={styles.thumbActionRow}>
          <button
            type="button"
            className={styles.mixerDrawerToggle}
            aria-expanded={mixerOpen}
            onClick={() => setMixerOpen((prev) => !prev)}
          >
            <span>Touch Mixer</span>
            <span className={styles.mixerToggleMeta}>{mixerOpen ? 'HIDE' : 'OPEN'}</span>
          </button>

          <button
            type="button"
            className={styles.clipperCta}
            onClick={() => setClipBannerOpen((prev) => !prev)}
          >
            Clip Last 10s
          </button>
        </div>

        <PanicBar activeVoices={activeVoicesCount} compact onPanicStop={handlePanicStop} />
      </section>
    </div>
  );
}
