import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  FaderSlider,
  PadButton,
  PanicBar,
  ViewStateBanner,
  usePrefersReducedMotion,
  type BoardProfile,
  type BusFaderState,
  type BusGainState,
  type BusId,
  type ViewPreviewState,
} from '@klipdeck/shared-ui';
import { OledDimOverlay } from '../components/OledDimOverlay';
import type {
  AudioHealthState,
  ClipFlowStatus,
  ClipPreviewData,
  MobilePadRuntime,
  SocketConnectionStatus,
  VuLevelsListener,
} from '../hooks/useDeckSocket';
import { triggerTactileHaptic } from '../utils/haptics';
import { LiveClipperTrim } from './LiveClipperTrim';
import styles from './PadGrid.module.css';

const BUS_META: Record<
  BusId,
  { label: string; accent: BusFaderState['accent']; channels: 1 | 2 }
> = {
  mic: { label: 'Mic', accent: 'success', channels: 1 },
  ambience: { label: 'Ambience', accent: 'ambience', channels: 2 },
  sfx: { label: 'SFX', accent: 'primary', channels: 2 },
  monitor: { label: 'Monitor', accent: 'neutral', channels: 2 },
};

const BUS_ORDER: BusId[] = ['mic', 'ambience', 'sfx', 'monitor'];

function buildInitialFaders(busStates: BusGainState[]): BusFaderState[] {
  const byId = new Map(busStates.map((b) => [b.bus, b]));
  return BUS_ORDER.map((id) => {
    const state = byId.get(id);
    const meta = BUS_META[id];
    return {
      id,
      label: meta.label,
      gainDb: state?.gain_db ?? 0,
      muted: state?.muted ?? false,
      accent: meta.accent,
      peakDbL: -60,
      peakDbR: -60,
      channels: meta.channels,
    };
  });
}

interface MobileMixerSheetProps {
  busStates: BusGainState[];
  autoDuckingEnabled: boolean;
  duckingAttenuationDb: number;
  subscribeVuLevels: (listener: VuLevelsListener) => () => void;
  isError: boolean;
  onSetBusGain: (bus: BusId, gainDb: number, muted: boolean) => void;
}

// Isolated via React.memo + direct subscription so 20 Hz VuLevels telemetry never re-renders PadGrid
const MobileMixerSheet = memo(function MobileMixerSheet({
  busStates,
  autoDuckingEnabled,
  duckingAttenuationDb,
  subscribeVuLevels,
  isError,
  onSetBusGain,
}: MobileMixerSheetProps) {
  const [faders, setFaders] = useState<BusFaderState[]>(() => buildInitialFaders(busStates));
  const [duckingActive, setDuckingActive] = useState(false);
  const fadersRef = useRef(faders);
  fadersRef.current = faders;

  // Sync authoritative gain/mute changes from StateSync while preserving live VU peaks
  useEffect(() => {
    const byId = new Map(busStates.map((b) => [b.bus, b]));
    setFaders((prev) =>
      prev.map((fader) => {
        const synced = byId.get(fader.id);
        if (!synced) return fader;
        if (synced.gain_db === fader.gainDb && synced.muted === fader.muted) {
          return fader;
        }
        return {
          ...fader,
          gainDb: synced.gain_db,
          muted: synced.muted,
          peakDbL: synced.muted ? -60 : fader.peakDbL,
          peakDbR: synced.muted ? -60 : fader.peakDbR,
        };
      }),
    );
  }, [busStates]);

  useEffect(() => {
    return subscribeVuLevels((event) => {
      setDuckingActive(event.ducking_active);
      const levelByBus = new Map(event.buses.map((b) => [b.bus, b]));
      setFaders((prev) =>
        prev.map((fader) => {
          if (isError || fader.muted) {
            return fader.peakDbL === -60 && fader.peakDbR === -60
              ? fader
              : { ...fader, peakDbL: -60, peakDbR: -60 };
          }
          const vu = levelByBus.get(fader.id);
          if (!vu) return fader;
          return {
            ...fader,
            peakDbL: vu.peak_db_l,
            peakDbR: vu.peak_db_r,
          };
        }),
      );
    });
  }, [isError, subscribeVuLevels]);

  const handleChangeFader = useCallback(
    (id: string, nextDb: number) => {
      const busId = id as BusId;
      const current = fadersRef.current.find((f) => f.id === busId);
      const currentMuted = current?.muted ?? false;
      setFaders((prev) =>
        prev.map((f) => (f.id === busId ? { ...f, gainDb: nextDb } : f)),
      );
      onSetBusGain(busId, nextDb, currentMuted);
    },
    [onSetBusGain],
  );

  const handleToggleMute = useCallback(
    (id: string) => {
      const busId = id as BusId;
      const current = fadersRef.current.find((f) => f.id === busId);
      if (!current) return;
      const nextMuted = !current.muted;
      setFaders((prev) =>
        prev.map((f) =>
          f.id === busId
            ? {
                ...f,
                muted: nextMuted,
                peakDbL: nextMuted ? -60 : f.peakDbL,
                peakDbR: nextMuted ? -60 : f.peakDbR,
              }
            : f,
        ),
      );
      onSetBusGain(busId, current.gainDb, nextMuted);
    },
    [onSetBusGain],
  );

  return (
    <div className={styles.mixerSheet}>
      <div className={styles.mixerDuckBanner}>
        <span>Touch Mixer · 48 kHz</span>
        <span className={duckingActive && autoDuckingEnabled ? styles.mixerDuckActive : undefined}>
          {autoDuckingEnabled
            ? duckingActive
              ? `Ducking ${duckingAttenuationDb.toFixed(0)} dB`
              : 'Auto-Duck Armed'
            : 'Auto-Duck Off'}
        </span>
      </div>
      <div className={styles.mobileFaderBank}>
        {faders.map((fader) => {
          const duckOffset =
            duckingActive &&
            autoDuckingEnabled &&
            (fader.id === 'ambience' || fader.id === 'sfx')
              ? duckingAttenuationDb
              : 0;
          return (
            <FaderSlider
              key={fader.id}
              id={fader.id}
              label={fader.label}
              gainDb={fader.gainDb}
              muted={fader.muted}
              showSolo={false}
              accent={fader.accent}
              compact
              duckOffsetDb={duckOffset}
              peakDbL={isError ? -60 : fader.peakDbL}
              peakDbR={isError ? -60 : fader.peakDbR}
              channels={fader.channels}
              onChangeGainDb={handleChangeFader}
              onToggleMute={handleToggleMute}
            />
          );
        })}
      </div>
    </div>
  );
});

export interface PadGridProps {
  profiles: BoardProfile[];
  activeProfileId: string;
  activeBoardId: string;
  busStates: BusGainState[];
  autoDuckingEnabled: boolean;
  padRuntime: Record<string, MobilePadRuntime>;
  connectionStatus: SocketConnectionStatus;
  isOffline?: boolean;
  hasSyncedOnce: boolean;
  audioHealth: AudioHealthState;
  previewState?: ViewPreviewState;
  clipModalOpen: boolean;
  clipPreview: ClipPreviewData | null;
  clipStatus: ClipFlowStatus;
  clipError: string | null;
  subscribeVuLevels: (listener: VuLevelsListener) => () => void;
  onTriggerPad: (padId: string) => void;
  onReleasePad: (padId: string) => void;
  onPlaybackComplete: (padId: string) => void;
  onPanicStop: () => void;
  onSetBusGain: (bus: BusId, gainDb: number, muted: boolean) => void;
  onRequestClipSnapshot: () => void;
  onSaveAndPlayClip: (params: {
    startMs: number;
    endMs: number;
    title: string;
    boardId: string;
  }) => void;
  onCloseClipper: () => void;
  onReconnect: () => void;
  disableEffectsOnOledDim?: boolean;
}

export function PadGrid({
  profiles,
  activeProfileId,
  activeBoardId,
  busStates,
  autoDuckingEnabled,
  padRuntime,
  connectionStatus,
  isOffline = false,
  hasSyncedOnce,
  audioHealth,
  previewState = 'default',
  clipModalOpen,
  clipPreview,
  clipStatus,
  clipError,
  subscribeVuLevels,
  onTriggerPad,
  onReleasePad,
  onPlaybackComplete,
  onPanicStop,
  onSetBusGain,
  onRequestClipSnapshot,
  onSaveAndPlayClip,
  onCloseClipper,
  onReconnect,
  disableEffectsOnOledDim = false,
}: PadGridProps) {
  const prefersReducedMotion = usePrefersReducedMotion();

  const [selectedProfileId, setSelectedProfileId] = useState(activeProfileId);
  const [selectedBoardId, setSelectedBoardId] = useState(activeBoardId);
  const [busFilter, setBusFilter] = useState<'all' | 'ambience' | 'sfx'>('all');
  const [oledDim, setOledDim] = useState(false);
  const [mixerOpen, setMixerOpen] = useState(false);
  const [panicFadingIds, setPanicFadingIds] = useState<Record<string, boolean>>({});
  const panicTimerRef = useRef<number | null>(null);
  const lastServerProfileRef = useRef(activeProfileId);
  const lastServerBoardRef = useRef(activeBoardId);

  useEffect(() => {
    return () => {
      if (panicTimerRef.current !== null) window.clearTimeout(panicTimerRef.current);
    };
  }, []);

  // Reconcile local profile/board selection with incoming StateSync
  useEffect(() => {
    if (activeProfileId && activeProfileId !== lastServerProfileRef.current) {
      lastServerProfileRef.current = activeProfileId;
      setSelectedProfileId(activeProfileId);
    } else if (
      profiles.length > 0 &&
      !profiles.some((profile) => profile.id === selectedProfileId)
    ) {
      setSelectedProfileId(activeProfileId || profiles[0].id);
    }
  }, [activeProfileId, profiles, selectedProfileId]);

  const activeProfile = useMemo(
    () => profiles.find((profile) => profile.id === selectedProfileId) ?? profiles[0],
    [profiles, selectedProfileId],
  );

  useEffect(() => {
    if (!activeProfile) return;
    if (activeBoardId && activeBoardId !== lastServerBoardRef.current) {
      lastServerBoardRef.current = activeBoardId;
      if (activeProfile.boards.some((b) => b.id === activeBoardId)) {
        setSelectedBoardId(activeBoardId);
        return;
      }
    }
    if (!activeProfile.boards.some((b) => b.id === selectedBoardId)) {
      setSelectedBoardId(activeProfile.boards[0]?.id ?? '');
    }
  }, [activeBoardId, activeProfile, selectedBoardId]);

  const activeBoard = useMemo(() => {
    if (!activeProfile) return undefined;
    return (
      activeProfile.boards.find((board) => board.id === selectedBoardId) ?? activeProfile.boards[0]
    );
  }, [activeProfile, selectedBoardId]);

  const allBoardPads = useMemo(() => activeBoard?.pads ?? [], [activeBoard]);

  const filteredPads = useMemo(() => {
    if (busFilter === 'all') return allBoardPads;
    return allBoardPads.filter((pad) => pad.bus === busFilter);
  }, [allBoardPads, busFilter]);

  const activeVoicesCount = useMemo(
    () => Object.values(padRuntime).filter((entry) => entry.isPlaying).length,
    [padRuntime],
  );

  const hasLoneTrailingPad = filteredPads.length % 3 === 1;

  const handleToggleOledDim = useCallback(() => {
    triggerTactileHaptic(8, prefersReducedMotion);
    setOledDim((prev) => !prev);
  }, [prefersReducedMotion]);

  const handleToggleMixer = useCallback(() => {
    triggerTactileHaptic(8, prefersReducedMotion);
    setMixerOpen((prev) => !prev);
  }, [prefersReducedMotion]);

  const handleClipperTap = useCallback(() => {
    triggerTactileHaptic(10, prefersReducedMotion);
    onRequestClipSnapshot();
  }, [onRequestClipSnapshot, prefersReducedMotion]);

  const handleSelectProfile = useCallback(
    (profileId: string) => {
      setSelectedProfileId(profileId);
      const nextProfile = profiles.find((p) => p.id === profileId);
      if (nextProfile) {
        setSelectedBoardId(nextProfile.boards[0]?.id ?? '');
      }
    },
    [profiles],
  );

  const handlePanicStop = useCallback(() => {
    const fadingMap: Record<string, boolean> = {};
    for (const [padId, entry] of Object.entries(padRuntime)) {
      if (entry.isPlaying) {
        fadingMap[padId] = true;
      }
    }

    onPanicStop();
    triggerTactileHaptic([20, 30, 20], prefersReducedMotion);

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
  }, [onPanicStop, padRuntime, prefersReducedMotion]);

  const handleTriggerPad = useCallback(
    (padId: string) => {
      setPanicFadingIds((prev) => {
        if (!prev[padId]) return prev;
        const next = { ...prev };
        delete next[padId];
        return next;
      });
      onTriggerPad(padId);
      triggerTactileHaptic(12, prefersReducedMotion);
    },
    [onTriggerPad, prefersReducedMotion],
  );

  const isConnectionError =
    previewState === 'error' ||
    connectionStatus === 'error' ||
    connectionStatus === 'no_token';
  const isReconnecting =
    previewState === 'default' &&
    (isOffline || connectionStatus === 'connecting' || connectionStatus === 'reconnecting');

  const effectiveGridState: ViewPreviewState = useMemo(() => {
    if (previewState !== 'default') return previewState;
    if (connectionStatus === 'no_token') return 'error';
    if (!hasSyncedOnce && connectionStatus === 'error') return 'error';
    if (!hasSyncedOnce) return 'loading';
    if (filteredPads.length === 0) return 'empty';
    return 'default';
  }, [connectionStatus, filteredPads.length, hasSyncedOnce, previewState]);

  const showLiveConnectionBanner =
    previewState === 'default' && hasSyncedOnce && (isOffline || isConnectionError || isReconnecting);

  const showAudioHealthAlert =
    previewState === 'default' &&
    hasSyncedOnce &&
    (audioHealth.watchdogState !== 'Active' ||
      audioHealth.silentZeroMicDetected ||
      Boolean(audioHealth.errorMessage));

  const targetClipBoardId = activeBoard?.id || activeBoardId;
  const targetClipBoardName = activeBoard?.name;
  const duckingAttenuationDb = activeProfile?.ducking_attenuation_db ?? -10;

  return (
    <div className={`${styles.phoneShell} ${oledDim ? styles.oledDimShell : ''}`}>
      <div className={styles.topRegion}>
        <header className={styles.statusBar}>
          <div className={styles.statusTopRow}>
            <div
              className={`${styles.connPill} ${
                isConnectionError
                  ? styles.connPillError
                  : isReconnecting
                    ? styles.connPillWarning
                    : ''
              }`}
              role="status"
            >
              <span
                className={`${styles.connDot} ${
                  isConnectionError
                    ? styles.connDotError
                    : isReconnecting
                      ? styles.connDotWarning
                      : ''
                }`}
                aria-hidden="true"
              />
              <span className={styles.connText}>
                {previewState === 'error' ? (
                  'Connection Lost'
                ) : connectionStatus === 'no_token' ? (
                  'Pairing Required'
                ) : isOffline ? (
                  'Offline'
                ) : isConnectionError ? (
                  'Connection Lost'
                ) : isReconnecting ? (
                  connectionStatus === 'reconnecting' ? (
                    'Reconnecting…'
                  ) : (
                    'Connecting…'
                  )
                ) : (
                  <>
                    {typeof window !== 'undefined' &&
                    (window.location.hostname === '127.0.0.1' ||
                      window.location.hostname === 'localhost')
                      ? 'USB Secure'
                      : typeof window !== 'undefined' && window.isSecureContext
                        ? 'LAN Secure'
                        : 'LAN HTTP'}{' '}
                    ·{' '}
                    <span className={styles.monoNum}>
                      {Math.round(audioHealth.sampleRateHz / 1000)} kHz
                    </span>
                  </>
                )}
              </span>
            </div>

            <button
              type="button"
              className={`${styles.dimToggle} ${oledDim ? styles.dimToggleActive : ''}`}
              aria-pressed={oledDim}
              onClick={handleToggleOledDim}
            >
              OLED Dim: {oledDim ? 'ON' : 'OFF'}
            </button>
          </div>
        </header>

        <div className={styles.controlsHeader}>
        {profiles.length > 0 ? (
          <nav className={styles.boardScroller} aria-label="Soundboard profiles">
            {profiles.map((profile) => {
              const active = profile.id === activeProfile?.id;
              return (
                <button
                  key={profile.id}
                  type="button"
                  className={`${styles.boardPill} ${active ? styles.boardPillActive : ''}`}
                  aria-pressed={active}
                  onClick={() => handleSelectProfile(profile.id)}
                >
                  {profile.name}
                </button>
              );
            })}
          </nav>
        ) : null}

        {activeProfile && activeProfile.boards.length > 1 ? (
          <nav className={styles.boardScroller} aria-label="Soundboards in profile">
            {activeProfile.boards.map((board) => {
              const active = board.id === activeBoard?.id;
              return (
                <button
                  key={board.id}
                  type="button"
                  className={`${styles.subBoardPill} ${active ? styles.subBoardPillActive : ''}`}
                  aria-pressed={active}
                  onClick={() => setSelectedBoardId(board.id)}
                >
                  {board.name}
                </button>
              );
            })}
          </nav>
        ) : null}

        <div className={styles.busChips} role="group" aria-label="Filter pads by bus">
          {(['all', 'ambience', 'sfx'] as const).map((filter) => (
            <button
              key={filter}
              type="button"
              className={`${styles.busChip} ${busFilter === filter ? styles.busChipActive : ''}`}
              aria-pressed={busFilter === filter}
              onClick={() => setBusFilter(filter)}
            >
              {filter === 'all' ? 'All' : filter === 'ambience' ? 'Ambience' : 'SFX'}
            </button>
          ))}
        </div>

        {showLiveConnectionBanner ? (
          <div
            className={`${styles.healthAlertBanner} ${
              isConnectionError ? styles.healthAlertDanger : ''
            }`}
            role={isConnectionError ? 'alert' : 'status'}
          >
            <span className={styles.healthAlertText}>
              {isOffline
                ? 'You are offline. Reconnect to Wi-Fi or USB to trigger pads.'
                : isConnectionError
                  ? 'Disconnected from KlipDeck Desktop. Check Wi-Fi or USB cable.'
                  : 'Connection interrupted. Reconnecting to KlipDeck Desktop…'}
            </span>
            <button type="button" className={styles.bannerRetryBtn} onClick={onReconnect}>
              {isOffline ? 'Retry' : 'Reconnect'}
            </button>
          </div>
        ) : null}

        {showAudioHealthAlert ? (
          <div
            className={`${styles.healthAlertBanner} ${
              audioHealth.watchdogState === 'FallbackDummyClock' || Boolean(audioHealth.errorMessage)
                ? styles.healthAlertDanger
                : ''
            }`}
            role="status"
          >
            <span className={styles.healthAlertText}>
              {audioHealth.errorMessage
                ? audioHealth.errorMessage
                : audioHealth.silentZeroMicDetected
                  ? 'Mic input is silent. Unmute your mic or allow microphone access in OS privacy settings.'
                  : audioHealth.watchdogState === 'FallbackDummyClock'
                    ? 'Audio device stalled. Using silent clock—reconnect your headset or audio device on desktop.'
                    : 'Rebinding audio devices on desktop… Playback resumes automatically.'}
            </span>
          </div>
        ) : null}
        </div>
      </div>

      <main className={styles.gridScroll}>
        {effectiveGridState !== 'default' ? (
          <ViewStateBanner
            state={effectiveGridState}
            compact
            title={
              effectiveGridState === 'error'
                ? connectionStatus === 'no_token'
                  ? 'Pairing Token Required'
                  : 'Cannot Reach KlipDeck Desktop'
                : effectiveGridState === 'empty'
                  ? busFilter !== 'all' && allBoardPads.length > 0
                    ? `No ${busFilter === 'ambience' ? 'Ambience' : 'SFX'} Pads on This Board`
                    : 'No Pads on This Board'
                  : undefined
            }
            description={
              effectiveGridState === 'error'
                ? connectionStatus === 'no_token'
                  ? 'Scan the QR code in KlipDeck Desktop to open this remote with an active session token.'
                  : 'Connect phone and PC to the same Wi-Fi network, or run adb reverse tcp:47821 tcp:47821 over USB.'
                : effectiveGridState === 'empty'
                  ? busFilter !== 'all' && allBoardPads.length > 0
                    ? 'Show all pads or tap Clip Last 10s below to capture a new sound.'
                    : 'Add audio clips in KlipDeck Desktop, or tap Clip Last 10s below to capture one now.'
                  : undefined
            }
            primaryActionLabel={
              effectiveGridState === 'error'
                ? connectionStatus === 'no_token'
                  ? 'Retry Connection'
                  : 'Reconnect'
                : busFilter !== 'all' && allBoardPads.length > 0
                  ? 'Show All Pads'
                  : 'Clip Last 10s'
            }
            onPrimaryAction={() => {
              if (effectiveGridState === 'error') {
                onReconnect();
              } else if (busFilter !== 'all' && allBoardPads.length > 0) {
                setBusFilter('all');
              } else {
                handleClipperTap();
              }
            }}
          />
        ) : (
          <div className={styles.padGrid}>
            {filteredPads.map((pad, idx) => {
              const runtime = padRuntime[pad.id];
              return (
                <PadButton
                  key={pad.id}
                  id={pad.id}
                  title={pad.title}
                  mode={pad.mode}
                  bus={pad.bus}
                  category={pad.category}
                  lufs={pad.measured_lufs}
                  lufsGainDb={pad.lufs_gain_db}
                  durationSec={pad.duration_ms / 1000}
                  peaks={pad.peak_waveform}
                  isPlaying={runtime?.isPlaying ?? false}
                  progress={runtime?.progress ?? 0}
                  startedAtMs={runtime?.startedAtMs}
                  triggerNonce={runtime?.triggerNonce ?? 0}
                  panicFading={Boolean(panicFadingIds[pad.id])}
                  compact
                  oledDim={oledDim}
                  disableAnimationsOnOledDim={disableEffectsOnOledDim}
                  fullWidthMobile={hasLoneTrailingPad && idx === filteredPads.length - 1}
                  onTrigger={handleTriggerPad}
                  onRelease={onReleasePad}
                  onPlaybackComplete={onPlaybackComplete}
                />
              );
            })}
          </div>
        )}
      </main>

      <section className={styles.bottomDock} aria-label="Touch mixer, clipper, and panic controls">
        <div className={`${styles.mixerSheetWrap} ${mixerOpen ? styles.mixerSheetWrapOpen : ''}`}>
          <MobileMixerSheet
            busStates={busStates}
            autoDuckingEnabled={autoDuckingEnabled}
            duckingAttenuationDb={duckingAttenuationDb}
            subscribeVuLevels={subscribeVuLevels}
            isError={isConnectionError}
            onSetBusGain={onSetBusGain}
          />
        </div>

        <div className={styles.thumbDock}>
          <button
            type="button"
            className={styles.mixerDrawerToggle}
            aria-expanded={mixerOpen}
            onClick={handleToggleMixer}
          >
            <span>Touch Mixer</span>
            <span className={styles.mixerToggleMeta}>{mixerOpen ? 'Hide' : 'Open'}</span>
          </button>

          <button
            type="button"
            className={styles.clipperCta}
            onClick={handleClipperTap}
          >
            Clip Last 10s
          </button>
        </div>

        <PanicBar activeVoices={activeVoicesCount} compact onPanicStop={handlePanicStop} />
      </section>

      <LiveClipperTrim
        isOpen={clipModalOpen}
        status={clipStatus}
        clipPreview={clipPreview}
        activeBoardId={targetClipBoardId}
        activeBoardName={targetClipBoardName}
        errorMessage={clipError}
        onRetrySnapshot={handleClipperTap}
        onSaveAndPlay={onSaveAndPlayClip}
        onClose={onCloseClipper}
      />

      <OledDimOverlay enabled={oledDim} />
    </div>
  );
}
