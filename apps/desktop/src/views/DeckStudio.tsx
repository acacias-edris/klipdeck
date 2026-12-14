import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type DragEvent,
  type FormEvent,
} from 'react';
import {
  KlipDeckLogo,
  PadButton,
  PanicBar,
  ViewStateBanner,
  usePrefersReducedMotion,
  type Board,
  type BoardProfile,
  type BusGainState,
  type BusId,
  type ServerEvent,
  type SoundPad,
  type ViewPreviewState,
} from '@klipdeck/shared-ui';
import {
  deleteProfile,
  exportKlipdeckPack,
  formatIpcError,
  getAudioHealth,
  getInitialState,
  getRnnoiseEnabled,
  importAudioBytes,
  importAudioFile,
  importKlipdeckPack,
  importKlipdeckPackBytes,
  isTauriRuntime,
  listenImportProgress,
  listenKlipdeckEvents,
  listenNativeFileDrop,
  panicStopAll,
  releasePad,
  saveBoard,
  saveProfile,
  setActiveBoard,
  setAutoDucking,
  setBusGain,
  setRnnoiseEnabled,
  triggerPad,
} from '../api/tauriClient';
import { ClipperModal } from '../components/ClipperModal';
import { QrPairingModal } from '../components/QrPairingModal';
import { QuickSearchPalette } from '../components/QuickSearchPalette';
import { StudioMixer, type VuLevelsEvent } from '../components/StudioMixer';
import type { ImportProgressEvent, PreviewMode } from '../types/ipc';
import styles from './DeckStudio.module.css';

export interface DeckStudioProps {
  previewMode?: PreviewMode | null;
}

type AudioHealthPayload = Extract<ServerEvent, { type: 'AudioHealthStatus' }>;

interface ActivePadVisualState {
  isPlaying: boolean;
  progress: number;
  startedAtMs?: number;
  triggerNonce: number;
}

interface NoticeBanner {
  tone: 'info' | 'success' | 'error';
  text: string;
}

const SUPPORTED_AUDIO_EXTENSIONS = ['.mp3', '.wav', '.ogg', '.flac', '.opus', '.m4a'];

function hasSupportedAudioExtension(name: string): boolean {
  const lower = name.toLowerCase();
  return SUPPORTED_AUDIO_EXTENSIONS.some((ext) => lower.endsWith(ext));
}

function isPackExtension(name: string): boolean {
  return name.toLowerCase().endsWith('.klipdeck');
}

function fileBasename(pathOrName: string): string {
  const parts = pathOrName.split(/[/\\]/);
  return parts[parts.length - 1] || pathOrName;
}

function formatImportStage(stage: ImportProgressEvent['stage']): string {
  switch (stage) {
    case 'decoding':
      return 'Decoding…';
    case 'normalizing':
      return 'Scanning LUFS (-14.0)…';
    case 'saving':
      return 'Caching 64 KB Header…';
    case 'done':
      return 'Imported';
    case 'error':
      return 'Import Failed';
  }
}

function createId(prefix: string): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `${prefix}-${crypto.randomUUID().slice(0, 8)}`;
  }
  return `${prefix}-${Date.now().toString(36)}`;
}

export function DeckStudio({ previewMode = null }: DeckStudioProps) {
  const prefersReducedMotion = usePrefersReducedMotion();

  const [viewState, setViewState] = useState<ViewPreviewState>(() => {
    if (previewMode === 'loading' || previewMode === 'empty' || previewMode === 'error') {
      return previewMode;
    }
    return previewMode === 'demo' ? 'default' : 'loading';
  });
  const [fatalErrorMsg, setFatalErrorMsg] = useState<string | null>(null);

  const [profiles, setProfiles] = useState<BoardProfile[]>([]);
  const [activeProfileId, setActiveProfileId] = useState<string>('');
  const [activeBoardId, setActiveBoardId] = useState<string>('');
  const [busStates, setBusStates] = useState<BusGainState[]>([]);
  const [autoDuckingEnabled, setAutoDuckingEnabled] = useState<boolean>(true);
  const [initialDuckingActive, setInitialDuckingActive] = useState<boolean>(false);
  const [rnnoiseEnabled, setRnnoiseEnabledState] = useState<boolean>(true);
  const [audioHealth, setAudioHealth] = useState<AudioHealthPayload | null>(null);

  const [activePads, setActivePads] = useState<Record<string, ActivePadVisualState>>({});
  const [panicFadingIds, setPanicFadingIds] = useState<Record<string, boolean>>({});
  const [busFilter, setBusFilter] = useState<'all' | 'ambience' | 'sfx'>('all');

  const [isSearchOpen, setIsSearchOpen] = useState(false);
  const [isQrOpen, setIsQrOpen] = useState(false);
  const [isClipperOpen, setIsClipperOpen] = useState(false);

  const [creatingKind, setCreatingKind] = useState<'profile' | 'board' | null>(null);
  const [createName, setCreateName] = useState('');
  const [confirmDeleteProfileId, setConfirmDeleteProfileId] = useState<string | null>(null);

  const [isDragOver, setIsDragOver] = useState(false);
  const [importProgressMap, setImportProgressMap] = useState<Record<string, ImportProgressEvent>>(
    {},
  );
  const [notice, setNotice] = useState<NoticeBanner | null>(null);

  const vuHandlerRef = useRef<((event: VuLevelsEvent) => void) | null>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const panicTimerRef = useRef<number | null>(null);
  const noticeTimerRef = useRef<number | null>(null);
  const audioFileInputRef = useRef<HTMLInputElement>(null);
  const packFileInputRef = useRef<HTMLInputElement>(null);
  const createInputRef = useRef<HTMLInputElement>(null);

  const activeBoardIdRef = useRef(activeBoardId);
  activeBoardIdRef.current = activeBoardId;
  const profilesRef = useRef(profiles);
  profilesRef.current = profiles;

  const registerVuHandler = useCallback((handler: (event: VuLevelsEvent) => void) => {
    vuHandlerRef.current = handler;
    return () => {
      if (vuHandlerRef.current === handler) {
        vuHandlerRef.current = null;
      }
    };
  }, []);

  const showNotice = useCallback((tone: NoticeBanner['tone'], text: string, autoClearMs = 4500) => {
    setNotice({ tone, text });
    if (noticeTimerRef.current !== null) {
      window.clearTimeout(noticeTimerRef.current);
      noticeTimerRef.current = null;
    }
    if (autoClearMs > 0) {
      noticeTimerRef.current = window.setTimeout(() => {
        setNotice(null);
      }, autoClearMs);
    }
  }, []);

  const applyStateSync = useCallback(
    (sync: Extract<ServerEvent, { type: 'StateSync' }>) => {
      setProfiles(sync.profiles);
      setActiveProfileId(sync.active_profile_id);
      setActiveBoardId(sync.active_board_id);
      setBusStates(sync.bus_states);
      setAutoDuckingEnabled(sync.auto_ducking_enabled);
      setInitialDuckingActive(sync.ducking_active);
      setFatalErrorMsg(null);
      setViewState('default');

      setActivePads((prev) => {
        const next: Record<string, ActivePadVisualState> = {};
        for (const padState of sync.active_pads) {
          if (!padState.is_playing) continue;
          const prevEntry = prev[padState.pad_id];
          const progress =
            padState.duration_ms > 0
              ? Math.min(1, Math.max(0, padState.position_ms / padState.duration_ms))
              : 0;
          next[padState.pad_id] = {
            isPlaying: true,
            progress,
            startedAtMs: performance.now() - padState.position_ms,
            triggerNonce: prevEntry?.isPlaying
              ? prevEntry.triggerNonce
              : (prevEntry?.triggerNonce ?? 0) + 1,
          };
        }
        return next;
      });
    },
    [],
  );

  const applyPadProgress = useCallback((evt: Extract<ServerEvent, { type: 'PadProgress' }>) => {
    setActivePads((prev) => {
      const prevEntry = prev[evt.pad_id];
      if (!evt.is_playing) {
        if (!prevEntry) return prev;
        const copy = { ...prev };
        delete copy[evt.pad_id];
        return copy;
      }
      const progress =
        evt.duration_ms > 0 ? Math.min(1, Math.max(0, evt.position_ms / evt.duration_ms)) : 0;
      const restarted =
        !prevEntry?.isPlaying ||
        (prevEntry.progress > 0.1 && progress < prevEntry.progress - 0.05);
      return {
        ...prev,
        [evt.pad_id]: {
          isPlaying: true,
          progress,
          startedAtMs: performance.now() - evt.position_ms,
          triggerNonce: restarted ? (prevEntry?.triggerNonce ?? 0) + 1 : prevEntry.triggerNonce,
        },
      };
    });
  }, []);

  const loadLiveState = useCallback(async () => {
    if (!isTauriRuntime()) {
      setFatalErrorMsg(
        'Launch KlipDeck via the desktop shell (`pnpm tauri dev`) for live audio routing, or append `?preview=demo` to inspect UI states.',
      );
      setViewState('error');
      return;
    }

    setViewState('loading');
    setFatalErrorMsg(null);
    try {
      const [sync, health, rnnoise] = await Promise.all([
        getInitialState(),
        getAudioHealth(),
        getRnnoiseEnabled().catch(() => true),
      ]);
      applyStateSync(sync);
      setAudioHealth(health);
      setRnnoiseEnabledState(rnnoise);
    } catch (err) {
      setFatalErrorMsg(formatIpcError(err));
      setViewState('error');
    }
  }, [applyStateSync]);

  // Preview mode loader (lazy dynamic import so production live bundles never pull mocks)
  useEffect(() => {
    if (!previewMode) return;
    let cancelled = false;
    void import('../mocks/deckFixtures').then(({ DECK_PROFILES, INITIAL_BUS_FADERS }) => {
      if (cancelled) return;
      const convertedProfiles: BoardProfile[] = DECK_PROFILES.map((p) => {
        const boardId = `${p.id}-board-1`;
        return {
          id: p.id,
          name: p.name,
          description: p.description,
          auto_ducking_enabled: p.autoDuckingEnabled,
          ducking_attenuation_db: -10,
          ptt_enabled: p.pttEnabled,
          boards: [
            {
              id: boardId,
              profile_id: p.id,
              name: 'Main Board',
              sort_order: 0,
              pads: p.pads.map((pad, idx) => ({
                id: pad.id,
                board_id: boardId,
                title: pad.title,
                file_path: `preview/${pad.id}.wav`,
                mode: pad.mode,
                bus: pad.bus,
                category: pad.category,
                choke_group: pad.chokeGroup,
                lufs_gain_db: Number((-14.0 - pad.lufs).toFixed(2)),
                measured_lufs: pad.lufs,
                user_gain_db: pad.gainDb,
                duration_ms: Math.round(pad.durationSec * 1000),
                peak_waveform: pad.peaks,
                hotkey: pad.hotkey,
                tags: pad.tags,
                sort_order: idx,
              })),
            },
          ],
        };
      });

      const initialActive: Record<string, ActivePadVisualState> = {};
      for (const p of DECK_PROFILES) {
        for (const pad of p.pads) {
          if (pad.isPlaying) {
            initialActive[pad.id] = {
              isPlaying: true,
              progress: pad.progress ?? 0,
              startedAtMs: undefined,
              triggerNonce: 1,
            };
          }
        }
      }

      setProfiles(convertedProfiles);
      setActiveProfileId(convertedProfiles[0]?.id ?? '');
      setActiveBoardId(convertedProfiles[0]?.boards[0]?.id ?? '');
      setBusStates(
        INITIAL_BUS_FADERS.map((f) => ({
          bus: f.id,
          gain_db: f.gainDb,
          muted: f.muted,
        })),
      );
      setAutoDuckingEnabled(convertedProfiles[0]?.auto_ducking_enabled ?? true);
      setActivePads(initialActive);
      setViewState(previewMode === 'demo' ? 'default' : previewMode);
    });
    return () => {
      cancelled = true;
    };
  }, [previewMode]);

  const handleImportFilesOrPaths = useCallback(
    async (items: { paths?: string[]; files?: File[] }) => {
      const boardId = activeBoardIdRef.current;
      if (items.paths) {
        for (const filePath of items.paths) {
          if (isPackExtension(filePath)) {
            try {
              const importedProfile = await importKlipdeckPack(filePath);
              showNotice('success', `Imported .klipdeck pack “${importedProfile.name}”.`);
              if (importedProfile.boards[0]) {
                await setActiveBoard(importedProfile.id, importedProfile.boards[0].id);
              }
            } catch (err) {
              showNotice('error', formatIpcError(err), 7000);
            }
            continue;
          }

          if (!hasSupportedAudioExtension(filePath)) {
            showNotice(
              'error',
              `Unsupported file “${fileBasename(filePath)}”. Drop .mp3, .wav, .ogg, .flac, .opus, .m4a, or .klipdeck.`,
              6000,
            );
            continue;
          }

          if (!boardId) {
            showNotice('error', 'Create or select a board before importing audio clips.', 6000);
            continue;
          }

          try {
            await importAudioFile(filePath, { boardId });
          } catch (err) {
            showNotice('error', `Failed to import ${fileBasename(filePath)}: ${formatIpcError(err)}`, 7000);
          }
        }
      }

      if (items.files) {
        for (const file of items.files) {
          if (isPackExtension(file.name)) {
            try {
              const bytes = new Uint8Array(await file.arrayBuffer());
              const importedProfile = await importKlipdeckPackBytes(file.name, bytes);
              showNotice('success', `Imported .klipdeck pack “${importedProfile.name}”.`);
              if (importedProfile.boards[0]) {
                await setActiveBoard(importedProfile.id, importedProfile.boards[0].id);
              }
            } catch (err) {
              showNotice('error', formatIpcError(err), 7000);
            }
            continue;
          }

          if (!hasSupportedAudioExtension(file.name)) {
            showNotice(
              'error',
              `Unsupported file “${file.name}”. Use .mp3, .wav, .ogg, .flac, .opus, .m4a, or .klipdeck.`,
              6000,
            );
            continue;
          }

          if (!boardId) {
            showNotice('error', 'Create or select a board before importing audio clips.', 6000);
            continue;
          }

          try {
            const bytes = new Uint8Array(await file.arrayBuffer());
            await importAudioBytes(file.name, bytes, { boardId });
          } catch (err) {
            showNotice('error', `Failed to import ${file.name}: ${formatIpcError(err)}`, 7000);
          }
        }
      }
    },
    [showNotice],
  );

  // Live Tauri IPC boot + event subscriptions
  useEffect(() => {
    if (previewMode) return;
    void loadLiveState();

    let disposed = false;
    const unlisteners: Array<() => void> = [];

    void listenKlipdeckEvents((event) => {
      if (disposed) return;
      switch (event.type) {
        case 'StateSync':
          applyStateSync(event);
          break;
        case 'PadProgress':
          applyPadProgress(event);
          break;
        case 'VuLevels':
          vuHandlerRef.current?.(event);
          break;
        case 'AudioHealthStatus':
          setAudioHealth(event);
          break;
        case 'ClipPreviewReady':
          break;
      }
    }).then((unlisten) => {
      if (disposed) unlisten();
      else unlisteners.push(unlisten);
    });

    void listenImportProgress((progressEvent) => {
      if (disposed) return;
      setImportProgressMap((prev) => ({
        ...prev,
        [progressEvent.file_path]: progressEvent,
      }));
      if (progressEvent.stage === 'done') {
        window.setTimeout(() => {
          setImportProgressMap((prev) => {
            const current = prev[progressEvent.file_path];
            if (!current || current.stage !== 'done') return prev;
            const copy = { ...prev };
            delete copy[progressEvent.file_path];
            return copy;
          });
        }, 2200);
      }
    }).then((unlisten) => {
      if (disposed) unlisten();
      else unlisteners.push(unlisten);
    });

    void listenNativeFileDrop({
      onHoverChange: (hovering) => {
        if (!disposed) setIsDragOver(hovering);
      },
      onDropPaths: (paths) => {
        if (!disposed) {
          void handleImportFilesOrPaths({ paths });
        }
      },
    }).then((unlisten) => {
      if (disposed) unlisten();
      else unlisteners.push(unlisten);
    });

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [applyPadProgress, applyStateSync, handleImportFilesOrPaths, loadLiveState, previewMode]);

  useEffect(() => {
    return () => {
      if (panicTimerRef.current !== null) window.clearTimeout(panicTimerRef.current);
      if (noticeTimerRef.current !== null) window.clearTimeout(noticeTimerRef.current);
    };
  }, []);

  const activeProfile = useMemo(
    () => profiles.find((profile) => profile.id === activeProfileId) ?? profiles[0],
    [activeProfileId, profiles],
  );

  const activeBoard = useMemo(() => {
    if (!activeProfile) return undefined;
    return (
      activeProfile.boards.find((board) => board.id === activeBoardId) ??
      activeProfile.boards[0]
    );
  }, [activeBoardId, activeProfile]);

  const activePadIdsMap = useMemo(() => {
    const map: Record<string, boolean> = {};
    for (const [id, state] of Object.entries(activePads)) {
      if (state.isPlaying) map[id] = true;
    }
    return map;
  }, [activePads]);

  const activeVoicesCount = useMemo(() => Object.keys(activePadIdsMap).length, [activePadIdsMap]);

  const filteredPads = useMemo(() => {
    if (!activeBoard) return [];
    if (busFilter === 'all') return activeBoard.pads;
    return activeBoard.pads.filter((pad) => pad.bus === busFilter);
  }, [activeBoard, busFilter]);

  const restoreFocus = useCallback(() => {
    requestAnimationFrame(() => previousFocusRef.current?.focus());
  }, []);

  const openSearchModal = useCallback(() => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsQrOpen(false);
    setIsClipperOpen(false);
    setIsSearchOpen(true);
  }, []);

  const closeSearchModal = useCallback(() => {
    setIsSearchOpen(false);
    restoreFocus();
  }, [restoreFocus]);

  const openQrModal = useCallback(() => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsSearchOpen(false);
    setIsClipperOpen(false);
    setIsQrOpen(true);
  }, []);

  const closeQrModal = useCallback(() => {
    setIsQrOpen(false);
    restoreFocus();
  }, [restoreFocus]);

  const openClipperModal = useCallback(() => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsSearchOpen(false);
    setIsQrOpen(false);
    setIsClipperOpen(true);
  }, []);

  const closeClipperModal = useCallback(() => {
    setIsClipperOpen(false);
    restoreFocus();
  }, [restoreFocus]);

  const handleClipSaved = useCallback(
    (savedPad: SoundPad) => {
      showNotice('success', `Saved clip “${savedPad.title}” to board.`);
      if (previewMode) {
        setProfiles((prev) =>
          prev.map((profile) => ({
            ...profile,
            boards: profile.boards.map((b) =>
              b.id === savedPad.board_id ? { ...b, pads: [...b.pads, savedPad] } : b,
            ),
          })),
        );
      }
    },
    [previewMode, showNotice],
  );

  const handlePanicStop = useCallback(() => {
    if (!previewMode && isTauriRuntime()) {
      void panicStopAll().catch((err) => showNotice('error', formatIpcError(err)));
    }

    const fadingMap: Record<string, boolean> = {};
    setActivePads((prev) => {
      for (const [id, st] of Object.entries(prev)) {
        if (st.isPlaying) fadingMap[id] = true;
      }
      return {};
    });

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
  }, [prefersReducedMotion, previewMode, showNotice]);

  const findPadById = useCallback((padId: string): SoundPad | undefined => {
    for (const profile of profilesRef.current) {
      for (const board of profile.boards) {
        const match = board.pads.find((p) => p.id === padId);
        if (match) return match;
      }
    }
    return undefined;
  }, []);

  const handleTriggerPad = useCallback(
    (padId: string) => {
      setPanicFadingIds((prev) => {
        if (!prev[padId]) return prev;
        const copy = { ...prev };
        delete copy[padId];
        return copy;
      });

      if (!previewMode && isTauriRuntime()) {
        void triggerPad(padId).catch((err) => showNotice('error', formatIpcError(err)));
      }

      const target = findPadById(padId);
      const now = performance.now();

      setActivePads((prev) => {
        const next = { ...prev };
        const existing = next[padId];

        if (target && (target.mode === 'Toggle' || target.mode === 'Loop') && existing?.isPlaying) {
          delete next[padId];
          return next;
        }

        if (target?.choke_group) {
          for (const profile of profilesRef.current) {
            for (const board of profile.boards) {
              for (const sibling of board.pads) {
                if (
                  sibling.id !== padId &&
                  sibling.choke_group === target.choke_group &&
                  next[sibling.id]
                ) {
                  delete next[sibling.id];
                }
              }
            }
          }
        }

        next[padId] = {
          isPlaying: true,
          progress: 0,
          startedAtMs: now,
          triggerNonce: (existing?.triggerNonce ?? 0) + 1,
        };
        return next;
      });
    },
    [findPadById, previewMode, showNotice],
  );

  const handleReleasePad = useCallback(
    (padId: string) => {
      if (!previewMode && isTauriRuntime()) {
        void releasePad(padId).catch((err) => showNotice('error', formatIpcError(err)));
      }
      setActivePads((prev) => {
        if (!prev[padId]) return prev;
        const copy = { ...prev };
        delete copy[padId];
        return copy;
      });
    },
    [previewMode, showNotice],
  );

  const handlePlaybackComplete = useCallback((padId: string) => {
    setActivePads((prev) => {
      if (!prev[padId]) return prev;
      const copy = { ...prev };
      delete copy[padId];
      return copy;
    });
  }, []);

  const handleSetBusGain = useCallback(
    (bus: BusId, gainDb: number, muted: boolean) => {
      if (!previewMode && isTauriRuntime()) {
        void setBusGain(bus, gainDb, muted).catch((err) =>
          showNotice('error', formatIpcError(err)),
        );
      }
    },
    [previewMode, showNotice],
  );

  const handleToggleAutoDucking = useCallback(() => {
    const nextEnabled = !autoDuckingEnabled;
    const attenuation = activeProfile?.ducking_attenuation_db ?? -10;
    setAutoDuckingEnabled(nextEnabled);
    if (!previewMode && isTauriRuntime()) {
      void setAutoDucking(nextEnabled, attenuation).catch((err) => {
        setAutoDuckingEnabled(!nextEnabled);
        showNotice('error', formatIpcError(err));
      });
    }
  }, [activeProfile?.ducking_attenuation_db, autoDuckingEnabled, previewMode, showNotice]);

  const handleToggleRnnoise = useCallback(() => {
    const nextEnabled = !rnnoiseEnabled;
    setRnnoiseEnabledState(nextEnabled);
    if (!previewMode && isTauriRuntime()) {
      void setRnnoiseEnabled(nextEnabled).catch((err) => {
        setRnnoiseEnabledState(!nextEnabled);
        showNotice('error', formatIpcError(err));
      });
    }
  }, [previewMode, rnnoiseEnabled, showNotice]);

  const handleSelectProfile = useCallback(
    async (profile: BoardProfile) => {
      setConfirmDeleteProfileId(null);
      const nextBoardId = profile.boards[0]?.id ?? '';
      setActiveProfileId(profile.id);
      setActiveBoardId(nextBoardId);
      setAutoDuckingEnabled(profile.auto_ducking_enabled);
      if (!previewMode && isTauriRuntime() && nextBoardId) {
        try {
          await setActiveBoard(profile.id, nextBoardId);
        } catch (err) {
          showNotice('error', formatIpcError(err));
        }
      }
    },
    [previewMode, showNotice],
  );

  const handleSelectBoard = useCallback(
    async (board: Board) => {
      setActiveBoardId(board.id);
      if (!previewMode && isTauriRuntime()) {
        try {
          await setActiveBoard(board.profile_id, board.id);
        } catch (err) {
          showNotice('error', formatIpcError(err));
        }
      }
    },
    [previewMode, showNotice],
  );

  const handleCreateSubmit = useCallback(
    async (event: FormEvent) => {
      event.preventDefault();
      const trimmed = createName.trim();
      if (!trimmed) return;

      if (creatingKind === 'profile') {
        const profileId = createId('profile');
        const boardId = createId('board');
        const newProfile: BoardProfile = {
          id: profileId,
          name: trimmed,
          description: 'Custom desktop soundboard profile',
          auto_ducking_enabled: true,
          ducking_attenuation_db: -10,
          ptt_enabled: false,
          boards: [
            {
              id: boardId,
              profile_id: profileId,
              name: 'Main Board',
              sort_order: 0,
              pads: [],
            },
          ],
        };
        if (previewMode) {
          setProfiles((prev) => [...prev, newProfile]);
          setActiveProfileId(profileId);
          setActiveBoardId(boardId);
          setCreatingKind(null);
          setCreateName('');
          return;
        }
        try {
          const saved = await saveProfile(newProfile);
          const firstBoardId = saved.boards[0]?.id ?? boardId;
          await setActiveBoard(saved.id, firstBoardId);
          setCreatingKind(null);
          setCreateName('');
          showNotice('success', `Created profile “${saved.name}”.`);
        } catch (err) {
          showNotice('error', formatIpcError(err));
        }
      } else if (creatingKind === 'board' && activeProfile) {
        const boardId = createId('board');
        const newBoard: Board = {
          id: boardId,
          profile_id: activeProfile.id,
          name: trimmed,
          sort_order: activeProfile.boards.length,
          pads: [],
        };
        if (previewMode) {
          setProfiles((prev) =>
            prev.map((p) =>
              p.id === activeProfile.id ? { ...p, boards: [...p.boards, newBoard] } : p,
            ),
          );
          setActiveBoardId(boardId);
          setCreatingKind(null);
          setCreateName('');
          return;
        }
        try {
          const saved = await saveBoard(newBoard);
          await setActiveBoard(activeProfile.id, saved.id);
          setCreatingKind(null);
          setCreateName('');
          showNotice('success', `Created board “${saved.name}”.`);
        } catch (err) {
          showNotice('error', formatIpcError(err));
        }
      }
    },
    [activeProfile, createName, creatingKind, previewMode, showNotice],
  );

  const handleDeleteActiveProfile = useCallback(async () => {
    if (!activeProfile || profiles.length <= 1) return;
    if (confirmDeleteProfileId !== activeProfile.id) {
      setConfirmDeleteProfileId(activeProfile.id);
      return;
    }

    setConfirmDeleteProfileId(null);
    if (previewMode) {
      const remaining = profiles.filter((p) => p.id !== activeProfile.id);
      setProfiles(remaining);
      setActiveProfileId(remaining[0]?.id ?? '');
      setActiveBoardId(remaining[0]?.boards[0]?.id ?? '');
      return;
    }

    try {
      await deleteProfile(activeProfile.id);
      showNotice('info', `Deleted profile “${activeProfile.name}”.`);
    } catch (err) {
      showNotice('error', formatIpcError(err));
    }
  }, [activeProfile, confirmDeleteProfileId, previewMode, profiles, showNotice]);

  const handleExportPack = useCallback(async () => {
    if (!activeProfile) return;
    if (previewMode) {
      showNotice('info', `Preview: exported ${activeProfile.name}.klipdeck`);
      return;
    }
    try {
      const dest = await exportKlipdeckPack(activeProfile.id);
      showNotice('success', `Exported pack to ${dest}`, 6000);
    } catch (err) {
      showNotice('error', formatIpcError(err), 7000);
    }
  }, [activeProfile, previewMode, showNotice]);

  const handleAudioFileChange = useCallback(
    (event: ChangeEvent<HTMLInputElement>) => {
      const files = event.target.files ? Array.from(event.target.files) : [];
      event.target.value = '';
      if (files.length === 0) return;
      void handleImportFilesOrPaths({ files });
    },
    [handleImportFilesOrPaths],
  );

  const handlePackFileChange = useCallback(
    (event: ChangeEvent<HTMLInputElement>) => {
      const files = event.target.files ? Array.from(event.target.files) : [];
      event.target.value = '';
      if (files.length === 0) return;
      void handleImportFilesOrPaths({ files });
    },
    [handleImportFilesOrPaths],
  );

  const handleHtmlDragOver = useCallback((event: DragEvent<HTMLElement>) => {
    if (event.dataTransfer.types.includes('Files')) {
      event.preventDefault();
      event.dataTransfer.dropEffect = 'copy';
      setIsDragOver(true);
    }
  }, []);

  const handleHtmlDragLeave = useCallback((event: DragEvent<HTMLElement>) => {
    if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
    setIsDragOver(false);
  }, []);

  const handleHtmlDrop = useCallback(
    (event: DragEvent<HTMLElement>) => {
      event.preventDefault();
      setIsDragOver(false);
      const files = Array.from(event.dataTransfer.files);
      if (files.length > 0) {
        void handleImportFilesOrPaths({ files });
      }
    },
    [handleImportFilesOrPaths],
  );

  useEffect(() => {
    const onGlobalKeyDown = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        if (isSearchOpen) {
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
        if (isSearchOpen) {
          event.preventDefault();
          closeSearchModal();
        } else if (isQrOpen) {
          event.preventDefault();
          closeQrModal();
        } else if (isClipperOpen) {
          event.preventDefault();
          closeClipperModal();
        } else if (creatingKind !== null) {
          event.preventDefault();
          setCreatingKind(null);
        }
      }
    };
    window.addEventListener('keydown', onGlobalKeyDown);
    return () => window.removeEventListener('keydown', onGlobalKeyDown);
  }, [
    closeClipperModal,
    closeQrModal,
    closeSearchModal,
    creatingKind,
    handlePanicStop,
    isClipperOpen,
    isQrOpen,
    isSearchOpen,
    openSearchModal,
  ]);

  useEffect(() => {
    if (creatingKind !== null) {
      requestAnimationFrame(() => createInputRef.current?.focus());
    }
  }, [creatingKind]);

  const handleSearchSelectPad = useCallback(
    (profileId: string, boardId: string, padId: string) => {
      setActiveProfileId(profileId);
      setActiveBoardId(boardId);
      if (!previewMode && isTauriRuntime()) {
        void setActiveBoard(profileId, boardId).catch(() => {});
      }
      handleTriggerPad(padId);
    },
    [handleTriggerPad, previewMode],
  );

  const isAudioError =
    viewState === 'error' ||
    (audioHealth !== null &&
      (audioHealth.watchdog_state !== 'Active' || Boolean(audioHealth.error_message)));
  const isAudioWarning = Boolean(audioHealth?.silent_zero_mic_detected && !isAudioError);

  const healthLabel = isAudioError
    ? 'Audio Stalled'
    : isAudioWarning
      ? 'Silent Mic'
      : 'Audio OK';

  const healthTooltip = audioHealth
    ? [
        `Watchdog: ${audioHealth.watchdog_state}`,
        `${(audioHealth.sample_rate_hz / 1000).toFixed(0)} kHz Stereo`,
        `RNNoise: ${rnnoiseEnabled ? 'ON' : 'OFF'}`,
        audioHealth.input_device_name ? `Mic: ${audioHealth.input_device_name}` : null,
        audioHealth.virtual_mic_name ? `Virtual Mic: ${audioHealth.virtual_mic_name}` : null,
        audioHealth.error_message ?? null,
      ]
        .filter(Boolean)
        .join(' • ')
    : previewMode === 'error'
      ? 'PipeWire Watchdog >500ms • Switched to Silent Clock'
      : `Audio Ready • RNNoise ${rnnoiseEnabled ? 'ON' : 'OFF'} • 48 kHz Stereo`;

  const importTasks = Object.values(importProgressMap);

  return (
    <div
      className={styles.shell}
      onDragOver={handleHtmlDragOver}
      onDragLeave={handleHtmlDragLeave}
      onDrop={handleHtmlDrop}
    >
      <input
        ref={audioFileInputRef}
        type="file"
        multiple
        accept=".mp3,.wav,.ogg,.flac,.opus,.m4a"
        className={styles.srOnly}
        aria-hidden="true"
        tabIndex={-1}
        onChange={handleAudioFileChange}
      />
      <input
        ref={packFileInputRef}
        type="file"
        accept=".klipdeck,.zip"
        className={styles.srOnly}
        aria-hidden="true"
        tabIndex={-1}
        onChange={handlePackFileChange}
      />

      <header className={styles.topBar}>
        <div className={styles.brandCluster}>
          <div className={styles.brandBadge}>
            <KlipDeckLogo size={28} />
            <span className={styles.brandTitle}>KLIPDECK</span>
          </div>

          <nav className={styles.profileSwitcher} aria-label="Soundboard profiles">
            {profiles.map((profile) => {
              const selected = profile.id === activeProfile?.id;
              return (
                <button
                  key={profile.id}
                  type="button"
                  className={`${styles.profilePill} ${selected ? styles.profilePillActive : ''}`}
                  aria-pressed={selected}
                  onClick={() => void handleSelectProfile(profile)}
                >
                  {profile.name}
                </button>
              );
            })}

            <button
              type="button"
              className={styles.ghostActionBtn}
              onClick={() => {
                setCreateName('');
                setCreatingKind((prev) => (prev === 'profile' ? null : 'profile'));
              }}
            >
              + Profile
            </button>

            {activeProfile && profiles.length > 1 ? (
              <button
                type="button"
                className={`${styles.ghostActionBtn} ${
                  confirmDeleteProfileId === activeProfile.id ? styles.dangerConfirmBtn : ''
                }`}
                onClick={() => void handleDeleteActiveProfile()}
              >
                {confirmDeleteProfileId === activeProfile.id ? 'Confirm Delete?' : 'Delete'}
              </button>
            ) : null}
          </nav>
        </div>

        <div className={styles.topActions}>
          <button type="button" className={styles.searchTrigger} onClick={openSearchModal}>
            <span>Search pads</span>
            <kbd className={styles.kbd}>Ctrl+K</kbd>
          </button>

          <button type="button" className={styles.clipperButton} onClick={openClipperModal}>
            Clip Last 10s
          </button>

          <button
            type="button"
            className={`${styles.healthPill} ${
              isAudioError
                ? styles.healthPillError
                : isAudioWarning
                  ? styles.healthPillWarning
                  : ''
            }`}
            title={healthTooltip}
            aria-label={healthTooltip}
            onClick={() => {
              if (!previewMode && isTauriRuntime()) {
                void getAudioHealth()
                  .then((h) => setAudioHealth(h))
                  .catch((err) => showNotice('error', formatIpcError(err)));
              }
            }}
          >
            <span
              className={`${styles.healthDot} ${
                isAudioError
                  ? styles.healthDotError
                  : isAudioWarning
                    ? styles.healthDotWarning
                    : ''
              }`}
              aria-hidden="true"
            />
            <span>{healthLabel}</span>
          </button>

          <button type="button" className={styles.qrButton} onClick={openQrModal}>
            Pair Phone QR
          </button>
        </div>
      </header>

      {creatingKind !== null ? (
        <form className={styles.createBar} onSubmit={(e) => void handleCreateSubmit(e)}>
          <label htmlFor="create-item-input" className={styles.createLabel}>
            {creatingKind === 'profile'
              ? 'New Profile Name'
              : `New Board in ${activeProfile?.name ?? 'Profile'}`}
          </label>
          <input
            ref={createInputRef}
            id="create-item-input"
            name="create-entity-name"
            type="text"
            autoComplete="off"
            value={createName}
            onChange={(e) => setCreateName(e.target.value)}
            placeholder={creatingKind === 'profile' ? 'Stream Setup…' : 'Boss Encounters…'}
            className={styles.createInput}
          />
          <button type="submit" className={styles.createSubmitBtn}>
            Create
          </button>
          <button
            type="button"
            className={styles.ghostActionBtn}
            onClick={() => setCreatingKind(null)}
          >
            Cancel
          </button>
        </form>
      ) : null}

      {notice ? (
        <div
          className={`${styles.noticeBar} ${
            notice.tone === 'error'
              ? styles.noticeError
              : notice.tone === 'success'
                ? styles.noticeSuccess
                : ''
          }`}
          role="status"
          aria-live="polite"
        >
          <span className={styles.noticeText}>{notice.text}</span>
          <button
            type="button"
            className={styles.noticeDismissBtn}
            onClick={() => setNotice(null)}
            aria-label="Dismiss notification"
          >
            Dismiss
          </button>
        </div>
      ) : null}

      {importTasks.length > 0 ? (
        <div className={styles.importProgressStrip} role="status" aria-live="polite">
          {importTasks.map((item) => (
            <div
              key={item.file_path}
              className={`${styles.importTaskItem} ${
                item.stage === 'error' ? styles.importTaskError : ''
              }`}
            >
              <span className={styles.importFileName}>{fileBasename(item.file_path)}</span>
              <span className={styles.importStage}>
                {item.error ? item.error : formatImportStage(item.stage)}
              </span>
              <span className={styles.monoNum}>{Math.round(item.progress)}%</span>
              {item.stage === 'error' ? (
                <button
                  type="button"
                  className={styles.noticeDismissBtn}
                  onClick={() =>
                    setImportProgressMap((prev) => {
                      const copy = { ...prev };
                      delete copy[item.file_path];
                      return copy;
                    })
                  }
                >
                  Clear
                </button>
              ) : null}
            </div>
          ))}
        </div>
      ) : null}

      <main className={styles.workspace}>
        <section className={styles.deckColumn} aria-label="Soundboard pad grid">
          <div className={styles.boardHeader}>
            <div className={styles.boardTitleGroup}>
              <h1 className={styles.boardTitle}>{activeProfile?.name ?? 'Soundboard'}</h1>

              {activeProfile && activeProfile.boards.length > 0 ? (
                <div className={styles.boardTabs} role="tablist" aria-label="Profile boards">
                  {activeProfile.boards.map((board) => {
                    const isCurrent = board.id === activeBoard?.id;
                    return (
                      <button
                        key={board.id}
                        type="button"
                        role="tab"
                        aria-selected={isCurrent}
                        className={`${styles.boardTab} ${
                          isCurrent ? styles.boardTabActive : ''
                        }`}
                        onClick={() => void handleSelectBoard(board)}
                      >
                        {board.name}
                      </button>
                    );
                  })}
                  <button
                    type="button"
                    className={styles.ghostActionBtn}
                    onClick={() => {
                      setCreateName('');
                      setCreatingKind((prev) => (prev === 'board' ? null : 'board'));
                    }}
                  >
                    + Board
                  </button>
                </div>
              ) : null}
            </div>

            <div className={styles.boardToolbar}>
              <div className={styles.filterTabs} role="group" aria-label="Filter pads by audio bus">
                {(['all', 'ambience', 'sfx'] as const).map((filter) => (
                  <button
                    key={filter}
                    type="button"
                    className={`${styles.filterTab} ${
                      busFilter === filter ? styles.filterTabActive : ''
                    }`}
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

              <div className={styles.ioActions}>
                <button
                  type="button"
                  className={styles.ioBtn}
                  onClick={() => audioFileInputRef.current?.click()}
                >
                  + Import Audio
                </button>
                <button
                  type="button"
                  className={styles.ioBtn}
                  onClick={() => packFileInputRef.current?.click()}
                >
                  Import Pack
                </button>
                <button
                  type="button"
                  className={styles.ioBtn}
                  disabled={!activeProfile}
                  onClick={() => void handleExportPack()}
                >
                  Export .klipdeck
                </button>
              </div>
            </div>
          </div>

          {viewState !== 'default' ? (
            <ViewStateBanner
              state={viewState}
              description={viewState === 'error' ? fatalErrorMsg ?? undefined : undefined}
              primaryActionLabel={viewState === 'error' ? 'Retry Connection' : 'Import Audio Clips'}
              secondaryActionLabel={
                viewState === 'error' ? 'Check Audio Health' : 'Import .klipdeck Pack'
              }
              onPrimaryAction={() => {
                if (viewState === 'error') {
                  if (previewMode) setViewState('default');
                  else void loadLiveState();
                } else {
                  if (previewMode) setViewState('default');
                  else audioFileInputRef.current?.click();
                }
              }}
              onSecondaryAction={() => {
                if (viewState === 'error') {
                  if (previewMode) setViewState('default');
                  else void getAudioHealth().then(setAudioHealth).catch(() => {});
                } else {
                  if (previewMode) setViewState('default');
                  else packFileInputRef.current?.click();
                }
              }}
            />
          ) : !activeBoard || activeBoard.pads.length === 0 ? (
            <ViewStateBanner
              state="empty"
              primaryActionLabel="Import Audio Clips"
              secondaryActionLabel="Import .klipdeck Pack"
              onPrimaryAction={() => audioFileInputRef.current?.click()}
              onSecondaryAction={() => packFileInputRef.current?.click()}
            />
          ) : filteredPads.length === 0 ? (
            <div className={styles.filterEmptyBox}>
              <p className={styles.filterEmptyText}>
                No pads assigned to {busFilter === 'ambience' ? 'Bus 2 Ambience' : 'Bus 3 SFX'} on
                this board.
              </p>
              <button
                type="button"
                className={styles.ioBtn}
                onClick={() => setBusFilter('all')}
              >
                Show All Buses
              </button>
            </div>
          ) : (
            <div className={styles.padGrid}>
              {filteredPads.map((pad) => {
                const runtime = activePads[pad.id];
                const effectiveLufs =
                  Math.abs(pad.measured_lufs + pad.lufs_gain_db + 14.0) <= 0.5
                    ? -14.0
                    : pad.measured_lufs;
                return (
                  <PadButton
                    key={pad.id}
                    id={pad.id}
                    title={pad.title}
                    mode={pad.mode}
                    bus={pad.bus}
                    category={pad.category}
                    lufs={effectiveLufs}
                    durationSec={pad.duration_ms / 1000}
                    peaks={pad.peak_waveform}
                    hotkey={pad.hotkey}
                    chokeGroup={pad.choke_group}
                    isPlaying={Boolean(runtime?.isPlaying)}
                    progress={runtime?.progress ?? 0}
                    startedAtMs={runtime?.startedAtMs}
                    triggerNonce={runtime?.triggerNonce ?? 0}
                    panicFading={Boolean(panicFadingIds[pad.id])}
                    onTrigger={handleTriggerPad}
                    onRelease={handleReleasePad}
                    onPlaybackComplete={handlePlaybackComplete}
                  />
                );
              })}
            </div>
          )}
        </section>

        <StudioMixer
          busStates={busStates}
          autoDuckingEnabled={autoDuckingEnabled}
          duckingAttenuationDb={activeProfile?.ducking_attenuation_db ?? -10}
          initialDuckingActive={initialDuckingActive}
          rnnoiseEnabled={rnnoiseEnabled}
          isError={isAudioError}
          previewMode={previewMode}
          demoActiveVoicesCount={previewMode ? activeVoicesCount : 0}
          registerVuHandler={registerVuHandler}
          onSetBusGain={handleSetBusGain}
          onToggleAutoDucking={handleToggleAutoDucking}
          onToggleRnnoise={handleToggleRnnoise}
        />
      </main>

      <PanicBar
        activeVoices={activeVoicesCount}
        shortcutHint="SHIFT+ESC"
        onPanicStop={handlePanicStop}
      />

      {isDragOver ? (
        <div className={styles.dropOverlay} aria-hidden="true">
          <div className={styles.dropBox}>
            <strong className={styles.dropTitle}>Drop Audio Clips or .klipdeck Pack</strong>
            <span className={styles.dropSub}>
              Supports .mp3, .wav, .ogg, .flac, .opus, .m4a (normalized to -14.0 LUFS) and
              .klipdeck archives
            </span>
          </div>
        </div>
      ) : null}

      <QuickSearchPalette
        isOpen={isSearchOpen}
        profiles={profiles}
        activePadIds={activePadIdsMap}
        onSelectPad={handleSearchSelectPad}
        onClose={closeSearchModal}
      />

      <QrPairingModal
        isOpen={isQrOpen}
        previewMode={previewMode}
        onClose={closeQrModal}
      />

      <ClipperModal
        isOpen={isClipperOpen}
        profiles={profiles}
        activeBoardId={activeBoard?.id ?? ''}
        previewMode={previewMode}
        onSaved={handleClipSaved}
        onClose={closeClipperModal}
      />
    </div>
  );
}
