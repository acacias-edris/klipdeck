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
  formatShortcutBadge,
  shortcutsMatch,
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
  getAutoProfileRules,
  getInitialState,
  getPttConfig,
  getRnnoiseEnabled,
  getShortcutSettings,
  importAudioBytes,
  importAudioFile,
  importKlipdeckPack,
  importKlipdeckPackBytes,
  isTauriRuntime,
  listenAutoProfileSwitch,
  listenImportProgress,
  listenKlipdeckEvents,
  listenNativeFileDrop,
  listenShortcutSettingsChanged,
  panicStopAll,
  releasePad,
  runAudioHealthCheck,
  saveBoard,
  saveProfile,
  setActiveBoard,
  setAutoDucking,
  setAutoProfileRules,
  setBusGain,
  setGlobalShortcutsEnabled,
  setHotkeyToggleChimeEnabled,
  setPttConfig,
  setRnnoiseEnabled,
  setShortcutRecordingMode,
  setToggleHotkeysShortcut,
  triggerPad,
} from '../api/tauriClient';
import { ClipperModal } from '../components/ClipperModal';
import { PadInspectorModal, type PadAnchorRect } from '../components/PadInspectorModal';
import { ProfileSettingsPopover } from '../components/ProfileSettingsPopover';
import { QrPairingModal } from '../components/QrPairingModal';
import { QuickSearchPalette } from '../components/QuickSearchPalette';
import { StudioMixer, type VuLevelsEvent } from '../components/StudioMixer';
import type {
  AudioHealthReport,
  AutoProfileRule,
  ImportProgressEvent,
  PreviewMode,
  PttConfig,
  ShortcutSettings,
} from '../types/ipc';
import { handleTablistKeyDown } from '../utils/a11y';
import { SetupWizard } from './SetupWizard';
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

const DEFAULT_ANTI_CHEAT_ADVISORY =
  'Opt-in Auto Push-to-Talk uses standard OS input APIs (Win32 SendInput on Windows; xdotool on Linux X11) and never hooks game processes or injects DLLs. Strict kernel anti-cheat systems including Riot Vanguard, Faceit, EAC, and BattlEye may block or flag synthetic OS key events, and Windows UIPI blocks synthetic input in elevated games. Keep Auto-PTT disabled for protected titles and use the QR Phone PWA or hardware triggers instead.';

const DEFAULT_PTT_CONFIG: PttConfig = {
  enabled: false,
  enabled_profile_ids: [],
  ptt_key: null,
  release_tail_ms: 100,
  anti_cheat_advisory: DEFAULT_ANTI_CHEAT_ADVISORY,
  acknowledged_advisory: false,
};

const DEFAULT_SHORTCUT_SETTINGS: ShortcutSettings = {
  global_shortcuts_enabled: true,
  toggle_hotkeys_shortcut: 'Ctrl+Shift+H',
  hotkey_toggle_chime_enabled: true,
  panic_shortcut: 'Shift+Esc',
  recording_mode: false,
  os_supported: true,
  registration_errors: [],
};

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
  const [isSetupOpen, setIsSetupOpen] = useState(false);
  const [isMixerDrawerOpen, setIsMixerDrawerOpen] = useState(false);
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  const [inspectingPadState, setInspectingPadState] = useState<{
    pad: SoundPad;
    anchorRect: PadAnchorRect | null;
  } | null>(null);

  const [healthReport, setHealthReport] = useState<AudioHealthReport | null>(null);
  const [isHealthRunning, setIsHealthRunning] = useState(false);
  const [healthError, setHealthError] = useState<string | null>(null);

  const [pttConfig, setPttConfigState] = useState<PttConfig>(DEFAULT_PTT_CONFIG);
  const [autoProfileRules, setAutoProfileRulesState] = useState<AutoProfileRule[]>([]);
  const [shortcutSettings, setShortcutSettings] = useState<ShortcutSettings>(
    DEFAULT_SHORTCUT_SETTINGS,
  );
  const [shortcutUpdateError, setShortcutUpdateError] = useState<string | null>(null);
  const isAnyRecorderRecordingRef = useRef(false);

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
      const [sync, health, rnnoise, ptt, rules, shortcuts] = await Promise.all([
        getInitialState(),
        getAudioHealth(),
        getRnnoiseEnabled().catch(() => true),
        getPttConfig().catch(() => DEFAULT_PTT_CONFIG),
        getAutoProfileRules().catch(() => [] as AutoProfileRule[]),
        getShortcutSettings().catch(() => DEFAULT_SHORTCUT_SETTINGS),
      ]);
      applyStateSync(sync);
      setAudioHealth(health);
      setRnnoiseEnabledState(rnnoise);
      setPttConfigState(ptt);
      setAutoProfileRulesState(rules);
      setShortcutSettings(shortcuts);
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

    void listenAutoProfileSwitch((switchEvt) => {
      if (disposed) return;
      const matchedProfile = profilesRef.current.find(
        (profile) => profile.id === switchEvt.target_profile_id,
      );
      if (matchedProfile) {
        setActiveProfileId(matchedProfile.id);
        const nextBoard = matchedProfile.boards[0]?.id;
        if (nextBoard) setActiveBoardId(nextBoard);
        showNotice(
          'info',
          `Auto-Profile matched ${switchEvt.app_name} → switched to “${matchedProfile.name}”.`,
        );
      }
    }).then((unlisten) => {
      if (disposed) unlisten();
      else unlisteners.push(unlisten);
    });

    void listenShortcutSettingsChanged((nextSettings) => {
      if (disposed) return;
      setShortcutSettings(nextSettings);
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
  }, [applyPadProgress, applyStateSync, handleImportFilesOrPaths, loadLiveState, previewMode, showNotice]);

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
    setIsSetupOpen(false);
    setIsSettingsOpen(false);
    setInspectingPadState(null);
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
    setIsSetupOpen(false);
    setIsSettingsOpen(false);
    setInspectingPadState(null);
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
    setIsSetupOpen(false);
    setIsSettingsOpen(false);
    setInspectingPadState(null);
    setIsClipperOpen(true);
  }, []);

  const closeClipperModal = useCallback(() => {
    setIsClipperOpen(false);
    restoreFocus();
  }, [restoreFocus]);

  const openSetupWizard = useCallback(() => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsSearchOpen(false);
    setIsQrOpen(false);
    setIsClipperOpen(false);
    setIsSettingsOpen(false);
    setInspectingPadState(null);
    setIsSetupOpen(true);
  }, []);

  const closeSetupWizard = useCallback(() => {
    setIsSetupOpen(false);
    restoreFocus();
  }, [restoreFocus]);

  const openPadInspector = useCallback((pad: SoundPad, anchorRect: PadAnchorRect | null) => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsSearchOpen(false);
    setIsQrOpen(false);
    setIsClipperOpen(false);
    setIsSetupOpen(false);
    setIsSettingsOpen(false);
    setInspectingPadState({ pad, anchorRect });
  }, []);

  const closePadInspector = useCallback(() => {
    setInspectingPadState(null);
    restoreFocus();
  }, [restoreFocus]);

  const openSettingsPopover = useCallback(() => {
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    setIsSearchOpen(false);
    setIsQrOpen(false);
    setIsClipperOpen(false);
    setIsSetupOpen(false);
    setInspectingPadState(null);
    setShortcutUpdateError(null);
    setIsSettingsOpen(true);
  }, []);

  const closeSettingsPopover = useCallback(() => {
    setIsSettingsOpen(false);
    setShortcutUpdateError(null);
    restoreFocus();
  }, [restoreFocus]);

  const handlePadUpdated = useCallback(
    (updatedPad: SoundPad, noticeText?: string) => {
      setProfiles((prev) =>
        prev.map((profile) => ({
          ...profile,
          boards: profile.boards.map((board) =>
            board.id === updatedPad.board_id
              ? {
                  ...board,
                  pads: board.pads.map((p) => (p.id === updatedPad.id ? updatedPad : p)),
                }
              : board,
          ),
        })),
      );
      setInspectingPadState((prev) =>
        prev && prev.pad.id === updatedPad.id ? { ...prev, pad: updatedPad } : prev,
      );
      if (noticeText) {
        showNotice('success', noticeText);
      }
    },
    [showNotice],
  );

  const handlePadHotkeyClearedOnOther = useCallback((otherPadId: string) => {
    setProfiles((prev) =>
      prev.map((profile) => ({
        ...profile,
        boards: profile.boards.map((board) => ({
          ...board,
          pads: board.pads.map((p) => (p.id === otherPadId ? { ...p, hotkey: undefined } : p)),
        })),
      })),
    );
  }, []);

  const handlePadDeleted = useCallback(
    (padId: string, padTitle: string) => {
      setProfiles((prev) =>
        prev.map((profile) => ({
          ...profile,
          boards: profile.boards.map((board) => ({
            ...board,
            pads: board.pads.filter((p) => p.id !== padId),
          })),
        })),
      );
      setActivePads((prev) => {
        if (!prev[padId]) return prev;
        const copy = { ...prev };
        delete copy[padId];
        return copy;
      });
      showNotice('info', `Deleted clip “${padTitle}”.`);
    },
    [showNotice],
  );

  const handleRunAudioHealthCheck = useCallback(async () => {
    if (previewMode) {
      setIsHealthRunning(true);
      setHealthError(null);
      if (previewMode === 'error') {
        setHealthReport(null);
        setHealthError('Preview: Audio backend stalled (>500 ms) on dummy clock.');
        setIsHealthRunning(false);
        return;
      }
      setHealthReport({
        overall_status: 'healthy',
        virtual_mic_detected: true,
        virtual_mic_name: 'KlipDeck Virtual Mic',
        virtual_mic_details: 'Detected PipeWire virtual mic \'KlipDeck Virtual Mic\' (48000 Hz, 2 ch).',
        watchdog_state: 'Active',
        silent_zero_mic_detected: false,
        bluetooth_hfp_detected: false,
        bluetooth_hfp_details: null,
        exclusive_mode_risk: false,
        exclusive_mode_details: null,
        diagnostic_tone_played: true,
        loopback_verified: true,
        sample_rate_hz: 48000,
        discord_checklist: [
          {
            id: 'discord-input-device',
            title: 'Set Discord Input Device',
            recommended_setting: 'Select "KlipDeck Virtual Mic" under Discord Voice & Video -> Input Device',
            why: 'Routes your denoised voice, soundboard pads, and ambience loops into Discord.',
            completed: false,
          },
          {
            id: 'discord-krisp-off',
            title: 'Disable Discord Krisp Noise Suppression',
            recommended_setting: 'Set Noise Suppression to None (Off)',
            why: 'KlipDeck already denoises your microphone with RNNoise before mixing.',
            completed: false,
          },
          {
            id: 'discord-echo-cancellation-off',
            title: 'Disable Discord Echo Cancellation',
            recommended_setting: 'Turn Echo Cancellation OFF',
            why: 'Prevents Discord from ducking or phase-distorting soundboard SFX.',
            completed: false,
          },
          {
            id: 'discord-agc-off',
            title: 'Disable Discord Automatic Gain Control',
            recommended_setting: 'Turn Automatic Gain Control (AGC) OFF',
            why: 'KlipDeck normalizes every pad to -14.0 LUFS with a -1.0 dBTP brickwall limiter.',
            completed: false,
          },
        ],
        remediation_steps: [],
      });
      setIsHealthRunning(false);
      return;
    }

    setIsHealthRunning(true);
    setHealthError(null);
    try {
      const report = await runAudioHealthCheck(true);
      setHealthReport(report);
      setAudioHealth((prev) => ({
        type: 'AudioHealthStatus',
        silent_zero_mic_detected: report.silent_zero_mic_detected,
        watchdog_state: report.watchdog_state,
        sample_rate_hz: report.sample_rate_hz,
        input_device_name: prev?.input_device_name,
        output_device_name: prev?.output_device_name,
        virtual_mic_name: report.virtual_mic_name ?? prev?.virtual_mic_name,
        error_message: report.overall_status === 'error' ? report.remediation_steps[0] : undefined,
      }));
    } catch (err) {
      setHealthError(formatIpcError(err));
    } finally {
      setIsHealthRunning(false);
    }
  }, [previewMode]);

  const handleToggleChecklistItem = useCallback((itemId: string) => {
    setHealthReport((prev) => {
      if (!prev) return prev;
      return {
        ...prev,
        discord_checklist: prev.discord_checklist.map((item) =>
          item.id === itemId ? { ...item, completed: !item.completed } : item,
        ),
      };
    });
  }, []);

  const isProfilePttEnabled = Boolean(
    activeProfile &&
      pttConfig.enabled &&
      pttConfig.enabled_profile_ids.includes(activeProfile.id),
  );

  const persistPttConfig = useCallback(
    async (nextConfig: PttConfig, previousConfig: PttConfig) => {
      setPttConfigState(nextConfig);
      if (previewMode || !isTauriRuntime()) return;
      try {
        const saved = await setPttConfig(nextConfig);
        setPttConfigState(saved);
      } catch (err) {
        setPttConfigState(previousConfig);
        showNotice('error', formatIpcError(err));
      }
    },
    [previewMode, showNotice],
  );

  const handleToggleProfilePtt = useCallback(() => {
    if (!activeProfile) return;
    const prev = pttConfig;
    const currentlyOn = prev.enabled && prev.enabled_profile_ids.includes(activeProfile.id);
    const nextIds = currentlyOn
      ? prev.enabled_profile_ids.filter((id) => id !== activeProfile.id)
      : prev.enabled_profile_ids.includes(activeProfile.id)
        ? prev.enabled_profile_ids
        : [...prev.enabled_profile_ids, activeProfile.id];
    const nextConfig: PttConfig = {
      ...prev,
      enabled: nextIds.length > 0,
      enabled_profile_ids: nextIds,
      ptt_key: currentlyOn ? prev.ptt_key : prev.ptt_key ?? 'V',
      acknowledged_advisory: currentlyOn ? prev.acknowledged_advisory : true,
    };
    void persistPttConfig(nextConfig, prev);
  }, [activeProfile, persistPttConfig, pttConfig]);

  const handleChangePttKey = useCallback(
    (nextKey: string | null) => {
      const prev = pttConfig;
      const trimmed = nextKey ? nextKey.trim() : '';
      const nextConfig: PttConfig = {
        ...prev,
        ptt_key: trimmed.length > 0 ? trimmed : null,
      };
      void persistPttConfig(nextConfig, prev);
    },
    [persistPttConfig, pttConfig],
  );

  const handleChangePttTailMs = useCallback(
    (tailMs: number) => {
      const prev = pttConfig;
      const nextConfig: PttConfig = {
        ...prev,
        release_tail_ms: tailMs,
      };
      void persistPttConfig(nextConfig, prev);
    },
    [persistPttConfig, pttConfig],
  );

  const handleToggleGlobalShortcuts = useCallback(async () => {
    const nextEnabled = !shortcutSettings.global_shortcuts_enabled;
    if (previewMode || !isTauriRuntime()) {
      setShortcutSettings((prev) => ({
        ...prev,
        global_shortcuts_enabled: nextEnabled,
      }));
      return;
    }
    try {
      const updated = await setGlobalShortcutsEnabled(nextEnabled);
      setShortcutSettings(updated);
    } catch (err) {
      showNotice('error', formatIpcError(err));
    }
  }, [previewMode, shortcutSettings.global_shortcuts_enabled, showNotice]);

  const handleChangeToggleShortcut = useCallback(
    async (next: string | null) => {
      setShortcutUpdateError(null);
      if (previewMode || !isTauriRuntime()) {
        if (next) {
          for (const profile of profilesRef.current) {
            for (const board of profile.boards) {
              for (const pad of board.pads) {
                if (pad.hotkey && shortcutsMatch(pad.hotkey, next)) {
                  setShortcutUpdateError(
                    `“${next}” is already assigned to pad “${pad.title}” (${profile.name}).`,
                  );
                  return;
                }
              }
            }
          }
        }
        setShortcutSettings((prev) => ({
          ...prev,
          toggle_hotkeys_shortcut: next,
        }));
        return;
      }
      try {
        const updated = await setToggleHotkeysShortcut(next);
        setShortcutSettings(updated);
      } catch (err) {
        setShortcutUpdateError(formatIpcError(err));
      }
    },
    [previewMode],
  );

  const handleToggleChime = useCallback(
    async (enabled: boolean) => {
      if (previewMode || !isTauriRuntime()) {
        setShortcutSettings((prev) => ({
          ...prev,
          hotkey_toggle_chime_enabled: enabled,
        }));
        return;
      }
      try {
        const updated = await setHotkeyToggleChimeEnabled(enabled);
        setShortcutSettings(updated);
      } catch (err) {
        showNotice('error', formatIpcError(err));
      }
    },
    [previewMode, showNotice],
  );

  const handleRecordingChange = useCallback(
    (recording: boolean) => {
      isAnyRecorderRecordingRef.current = recording;
      if (previewMode || !isTauriRuntime()) {
        setShortcutSettings((prev) => ({ ...prev, recording_mode: recording }));
        return;
      }
      void setShortcutRecordingMode(recording).then(
        (updated) => setShortcutSettings(updated),
        (err) => showNotice('error', formatIpcError(err)),
      );
    },
    [previewMode, showNotice],
  );

  const persistAutoProfileRules = useCallback(
    async (nextRules: AutoProfileRule[], prevRules: AutoProfileRule[]) => {
      setAutoProfileRulesState(nextRules);
      if (previewMode || !isTauriRuntime()) return;
      try {
        const saved = await setAutoProfileRules(nextRules);
        setAutoProfileRulesState(saved);
      } catch (err) {
        setAutoProfileRulesState(prevRules);
        showNotice('error', formatIpcError(err));
      }
    },
    [previewMode, showNotice],
  );

  const handleToggleAutoRule = useCallback(
    (ruleId: string) => {
      const prev = autoProfileRules;
      const next = prev.map((rule) =>
        rule.id === ruleId ? { ...rule, enabled: !rule.enabled } : rule,
      );
      void persistAutoProfileRules(next, prev);
    },
    [autoProfileRules, persistAutoProfileRules],
  );

  const handleChangeRuleTargetProfile = useCallback(
    (ruleId: string, targetProfileId: string) => {
      const prev = autoProfileRules;
      const next = prev.map((rule) =>
        rule.id === ruleId ? { ...rule, target_profile_id: targetProfileId } : rule,
      );
      void persistAutoProfileRules(next, prev);
    },
    [autoProfileRules, persistAutoProfileRules],
  );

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
      if (isAnyRecorderRecordingRef.current) {
        return;
      }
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
        } else if (isSetupOpen) {
          event.preventDefault();
          closeSetupWizard();
        } else if (inspectingPadState !== null) {
          event.preventDefault();
          closePadInspector();
        } else if (isSettingsOpen) {
          event.preventDefault();
          closeSettingsPopover();
        } else if (creatingKind !== null) {
          event.preventDefault();
          setCreatingKind(null);
        } else if (isMixerDrawerOpen) {
          event.preventDefault();
          setIsMixerDrawerOpen(false);
        }
      }
    };
    window.addEventListener('keydown', onGlobalKeyDown);
    return () => window.removeEventListener('keydown', onGlobalKeyDown);
  }, [
    closeClipperModal,
    closePadInspector,
    closeQrModal,
    closeSearchModal,
    closeSettingsPopover,
    closeSetupWizard,
    creatingKind,
    handlePanicStop,
    inspectingPadState,
    isClipperOpen,
    isMixerDrawerOpen,
    isQrOpen,
    isSearchOpen,
    isSettingsOpen,
    isSetupOpen,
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
  const activeInspectingPad = useMemo(() => {
    if (!inspectingPadState) return null;
    for (const profile of profiles) {
      for (const board of profile.boards) {
        const match = board.pads.find((p) => p.id === inspectingPadState.pad.id);
        if (match) return match;
      }
    }
    return inspectingPadState.pad;
  }, [inspectingPadState, profiles]);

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

            <button
              type="button"
              className={`${styles.settingsGearBtn} ${
                isSettingsOpen ? styles.settingsGearBtnActive : ''
              }`}
              aria-expanded={isSettingsOpen}
              aria-controls="profile-settings-popover"
              aria-label="Profile and global shortcut settings"
              title="Profile & Global Shortcut Settings"
              onClick={() => {
                if (isSettingsOpen) closeSettingsPopover();
                else openSettingsPopover();
              }}
            >
              <svg
                width="15"
                height="15"
                viewBox="0 0 16 16"
                fill="none"
                aria-hidden="true"
              >
                <path
                  d="M6.7 1.7h2.6l.4 1.7c.4.1.8.3 1.1.5l1.6-.7 1.8 1.8-.7 1.6c.2.3.4.7.5 1.1l1.7.4v2.6l-1.7.4c-.1.4-.3.8-.5 1.1l.7 1.6-1.8 1.8-1.6-.7c-.3.2-.7.4-1.1.5l-.4 1.7H6.7l-.4-1.7c-.4-.1-.8-.3-1.1-.5l-1.6.7-1.8-1.8.7-1.6c-.2-.3-.4-.7-.5-1.1l-1.7-.4V6.7l1.7-.4c.1-.4.3-.8.5-1.1l-.7-1.6 1.8-1.8 1.6.7c.3-.2.7-.4 1.1-.5l.4-1.7Z"
                  stroke="currentColor"
                  strokeWidth="1.35"
                  strokeLinejoin="round"
                />
                <circle cx="8" cy="8" r="2.1" stroke="currentColor" strokeWidth="1.35" />
              </svg>
              <span>Settings</span>
              {isProfilePttEnabled ? (
                <span className={styles.settingsWarnDot} aria-label="Auto-PTT active" />
              ) : null}
            </button>
          </nav>
        </div>

        <div className={styles.topActions}>
          <button
            type="button"
            className={`${styles.hotkeysPill} ${
              shortcutSettings.global_shortcuts_enabled
                ? styles.hotkeysPillOn
                : styles.hotkeysPillOff
            }`}
            aria-pressed={shortcutSettings.global_shortcuts_enabled}
            title={
              shortcutSettings.global_shortcuts_enabled
                ? 'Click to pause all pad hotkeys (Panic Stop & Toggle shortcut stay active)'
                : 'Click to resume all pad hotkeys'
            }
            onClick={() => void handleToggleGlobalShortcuts()}
          >
            <span className={styles.hotkeysDot} aria-hidden="true" />
            <span>
              Hotkeys: {shortcutSettings.global_shortcuts_enabled ? 'ON' : 'OFF'}
            </span>
            {shortcutSettings.toggle_hotkeys_shortcut ? (
              <kbd className={styles.kbd}>
                {formatShortcutBadge(shortcutSettings.toggle_hotkeys_shortcut)}
              </kbd>
            ) : null}
          </button>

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
            aria-label={`${healthTooltip} — Open audio setup & health check`}
            onClick={() => {
              if (!previewMode && isTauriRuntime()) {
                void getAudioHealth()
                  .then((h) => setAudioHealth(h))
                  .catch((err) => showNotice('error', formatIpcError(err)));
              }
              openSetupWizard();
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
            <span>{healthLabel} · Setup</span>
          </button>

          <button
            type="button"
            className={`${styles.mixerToggleBtn} ${isMixerDrawerOpen ? styles.mixerToggleBtnActive : ''}`}
            aria-expanded={isMixerDrawerOpen}
            aria-controls="studio-mixer-drawer"
            onClick={() => setIsMixerDrawerOpen((prev) => !prev)}
          >
            Mixer
          </button>

          <button type="button" className={styles.qrButton} onClick={openQrModal}>
            Pair Phone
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
                <div
                  className={styles.boardTabs}
                  role="tablist"
                  aria-label="Profile boards"
                  onKeyDown={handleTablistKeyDown}
                >
                  {activeProfile.boards.map((board) => {
                    const isCurrent = board.id === activeBoard?.id;
                    return (
                      <button
                        key={board.id}
                        type="button"
                        role="tab"
                        aria-selected={isCurrent}
                        tabIndex={isCurrent ? 0 : -1}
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
                {(['all', 'ambience', 'sfx'] as const).map((filter) => {
                  const isActive = busFilter === filter;
                  const activeClass = isActive
                    ? filter === 'ambience'
                      ? styles.filterTabAmbience
                      : filter === 'sfx'
                        ? styles.filterTabSfx
                        : styles.filterTabActive
                    : '';
                  return (
                    <button
                      key={filter}
                      type="button"
                      className={`${styles.filterTab} ${activeClass}`}
                      aria-pressed={isActive}
                      onClick={() => setBusFilter(filter)}
                    >
                      {filter === 'all'
                        ? 'All Buses'
                        : filter === 'ambience'
                          ? 'Bus 2 Ambience'
                          : 'Bus 3 SFX'}
                    </button>
                  );
                })}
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
                  else {
                    openSetupWizard();
                    void handleRunAudioHealthCheck();
                  }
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
                  <div
                    key={pad.id}
                    className={styles.padSlot}
                    onContextMenu={(event) => {
                      event.preventDefault();
                      openPadInspector(pad, {
                        top: event.clientY,
                        left: event.clientX,
                        right: event.clientX,
                        bottom: event.clientY,
                      });
                    }}
                  >
                    <PadButton
                      id={pad.id}
                      title={pad.title}
                      mode={pad.mode}
                      bus={pad.bus}
                      category={pad.category}
                      lufs={effectiveLufs}
                      durationSec={pad.duration_ms / 1000}
                      peaks={pad.peak_waveform}
                      hotkey={pad.hotkey}
                      hotkeyDimmed={!shortcutSettings.global_shortcuts_enabled}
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
                    <button
                      type="button"
                      className={styles.padEditBtn}
                      aria-label={`Edit ${pad.title}`}
                      title={`Edit ${pad.title} (or right-click)`}
                      onClick={(event) => {
                        const rect = event.currentTarget.parentElement?.getBoundingClientRect();
                        openPadInspector(
                          pad,
                          rect
                            ? {
                                top: rect.top,
                                left: rect.left,
                                right: rect.right,
                                bottom: rect.bottom,
                              }
                            : null,
                        );
                      }}
                    >
                      <span aria-hidden="true">⋯</span>
                    </button>
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {isMixerDrawerOpen ? (
          <div
            className={styles.mixerDrawerBackdrop}
            role="presentation"
            onClick={() => setIsMixerDrawerOpen(false)}
          />
        ) : null}

        <div
          id="studio-mixer-drawer"
          className={`${styles.mixerDrawerSlot} ${isMixerDrawerOpen ? styles.mixerDrawerSlotOpen : ''}`}
        >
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
            onCloseDrawer={() => setIsMixerDrawerOpen(false)}
          />
        </div>
      </main>

      <PanicBar
        activeVoices={activeVoicesCount}
        shortcutHint={formatShortcutBadge(shortcutSettings.panic_shortcut)}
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

      <SetupWizard
        isOpen={isSetupOpen}
        onClose={closeSetupWizard}
        report={healthReport}
        isRunning={isHealthRunning}
        errorMessage={healthError}
        onRunCheck={handleRunAudioHealthCheck}
        onToggleChecklistItem={handleToggleChecklistItem}
      />

      <ProfileSettingsPopover
        isOpen={isSettingsOpen}
        activeProfile={activeProfile}
        profiles={profiles}
        shortcutSettings={shortcutSettings}
        shortcutUpdateError={shortcutUpdateError}
        pttConfig={pttConfig}
        autoProfileRules={autoProfileRules}
        onClose={closeSettingsPopover}
        onChangeToggleShortcut={(next) => void handleChangeToggleShortcut(next)}
        onToggleChime={(enabled) => void handleToggleChime(enabled)}
        onRecordingChange={handleRecordingChange}
        onClearShortcutError={() => setShortcutUpdateError(null)}
        onToggleProfilePtt={handleToggleProfilePtt}
        onChangePttKey={handleChangePttKey}
        onChangePttTailMs={handleChangePttTailMs}
        onToggleAutoRule={handleToggleAutoRule}
        onChangeRuleTargetProfile={handleChangeRuleTargetProfile}
        onOpenQrPairing={openQrModal}
      />

      <PadInspectorModal
        pad={activeInspectingPad}
        anchorRect={inspectingPadState?.anchorRect ?? null}
        activeProfile={activeProfile}
        shortcutSettings={shortcutSettings}
        previewMode={previewMode}
        onRecordingChange={handleRecordingChange}
        onPadUpdated={handlePadUpdated}
        onPadHotkeyClearedOnOther={handlePadHotkeyClearedOnOther}
        onPadDeleted={handlePadDeleted}
        onClose={closePadInspector}
      />
    </div>
  );
}
