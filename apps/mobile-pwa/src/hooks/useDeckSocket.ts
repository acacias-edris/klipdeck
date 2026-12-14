import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  BoardProfile,
  BusGainState,
  BusId,
  ClientCommand,
  PadRuntimeState,
  ServerEvent,
  SoundPad,
  WatchdogState,
} from '@klipdeck/shared-ui';
import { triggerTactileHaptic } from '../utils/haptics';

export const SESSION_TOKEN_STORAGE_KEY = 'klipdeck_session_token';
export const HEARTBEAT_CHECK_INTERVAL_MS = 5000;
export const HEARTBEAT_STALE_TIMEOUT_MS = 20000;
export const VISIBILITY_RESYNC_THRESHOLD_MS = 2000;
export const MAX_RECONNECT_DELAY_MS = 15000;
export const CLIP_REQUEST_TIMEOUT_MS = 10000;

export type SocketConnectionStatus =
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'error'
  | 'no_token';

export type VuLevelsEvent = Extract<ServerEvent, { type: 'VuLevels' }>;
export type VuLevelsListener = (event: VuLevelsEvent) => void;

export interface AudioHealthState {
  silentZeroMicDetected: boolean;
  watchdogState: WatchdogState;
  sampleRateHz: number;
  inputDeviceName?: string;
  outputDeviceName?: string;
  virtualMicName?: string;
  errorMessage?: string;
}

export interface MobilePadRuntime {
  isPlaying: boolean;
  progress: number;
  startedAtMs?: number;
  triggerNonce: number;
}

export interface ClipPreviewData {
  clipId: string;
  durationMs: number;
  peakWaveform: number[];
  sampleRateHz: number;
}

export type ClipFlowStatus = 'idle' | 'loading' | 'saving' | 'empty' | 'error';

export interface PendingSavePlayIntent {
  boardId: string;
  title: string;
  prevPadIds: Set<string>;
  createdAtMs: number;
}

export const DEFAULT_BUS_STATES: BusGainState[] = [
  { bus: 'mic', gain_db: 0, muted: false },
  { bus: 'ambience', gain_db: 0, muted: false },
  { bus: 'sfx', gain_db: 0, muted: false },
  { bus: 'monitor', gain_db: 0, muted: false },
];

export const DEFAULT_AUDIO_HEALTH: AudioHealthState = {
  silentZeroMicDetected: false,
  watchdogState: 'Active',
  sampleRateHz: 48000,
};

export function stripUrlQueryToken(
  locationLike: Pick<Location, 'pathname' | 'search' | 'hash'>,
): { urlToken: string | null; cleanRelativeUrl: string } {
  try {
    const params = new URLSearchParams(locationLike.search);
    const urlToken = params.get('token')?.trim() || null;
    if (params.has('token')) {
      params.delete('token');
    }
    const remaining = params.toString();
    const cleanRelativeUrl = `${locationLike.pathname}${remaining ? `?${remaining}` : ''}${locationLike.hash}`;
    return { urlToken, cleanRelativeUrl };
  } catch {
    return {
      urlToken: null,
      cleanRelativeUrl: `${locationLike.pathname}${locationLike.hash}`,
    };
  }
}

export async function exchangeBootstrapToken(
  bootstrapToken: string,
  storage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null,
  fetchImpl: typeof fetch = fetch,
): Promise<string | null> {
  try {
    const response = await fetchImpl('/api/pair/verify', {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ token: bootstrapToken }),
    });
    if (!response.ok) {
      try {
        storage?.removeItem?.(SESSION_TOKEN_STORAGE_KEY);
      } catch {
        // Ignore storage errors
      }
      return null;
    }
    const payload = (await response.json()) as { verified?: boolean; token?: string };
    const perDeviceToken = payload?.token?.trim();
    if (perDeviceToken) {
      try {
        storage?.setItem(SESSION_TOKEN_STORAGE_KEY, perDeviceToken);
      } catch {
        // Ignore storage quota / privacy mode failures
      }
      return perDeviceToken;
    }
  } catch {
    // Fall back to existing token if transient network error occurs during verify
  }
  return null;
}

export function resolveSessionToken(
  search: string,
  storage?: Pick<Storage, 'getItem' | 'setItem'> | null,
): string | null {
  try {
    const params = new URLSearchParams(search);
    const urlToken = params.get('token')?.trim();
    if (urlToken) {
      try {
        storage?.setItem(SESSION_TOKEN_STORAGE_KEY, urlToken);
      } catch {
        // Ignore storage quota / privacy mode failures
      }
      return urlToken;
    }
  } catch {
    // Ignore malformed query string
  }

  try {
    const stored = storage?.getItem(SESSION_TOKEN_STORAGE_KEY)?.trim();
    return stored || null;
  } catch {
    return null;
  }
}

export function buildDeckWebSocketUrl(
  locationLike: Pick<Location, 'protocol' | 'host'>,
  token: string,
): string {
  const protocol = locationLike.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${protocol}//${locationLike.host}/ws?token=${encodeURIComponent(token)}`;
}

export function computeReconnectDelayMs(attempt: number): number {
  const clampedAttempt = Math.max(0, Math.min(8, attempt));
  return Math.min(MAX_RECONNECT_DELAY_MS, 500 * Math.pow(2, clampedAttempt));
}

export function collectAllPadIds(profiles: BoardProfile[]): Set<string> {
  const ids = new Set<string>();
  for (const profile of profiles) {
    for (const board of profile.boards) {
      for (const pad of board.pads) {
        ids.add(pad.id);
      }
    }
  }
  return ids;
}

export function findSavedClipPad(
  profiles: BoardProfile[],
  intent: PendingSavePlayIntent,
): SoundPad | null {
  const candidates: SoundPad[] = [];

  for (const profile of profiles) {
    for (const board of profile.boards) {
      if (board.id !== intent.boardId) continue;
      for (const pad of board.pads) {
        if (!intent.prevPadIds.has(pad.id)) {
          candidates.push(pad);
        }
      }
    }
  }

  if (candidates.length === 0) {
    for (const profile of profiles) {
      for (const board of profile.boards) {
        for (const pad of board.pads) {
          if (!intent.prevPadIds.has(pad.id)) {
            candidates.push(pad);
          }
        }
      }
    }
  }

  if (candidates.length === 0) return null;

  const normalizedTitle = intent.title.trim().toLowerCase();
  const titleMatch = candidates.find((p) => p.title.trim().toLowerCase() === normalizedTitle);
  return titleMatch ?? candidates[candidates.length - 1] ?? null;
}

function mapActivePadsToRuntime(
  activePads: PadRuntimeState[],
  prevRuntime: Record<string, MobilePadRuntime>,
  nowPerfMs: number,
): Record<string, MobilePadRuntime> {
  const next: Record<string, MobilePadRuntime> = {};
  for (const pad of activePads) {
    if (!pad.is_playing) continue;
    const progress =
      pad.duration_ms > 0 ? Math.max(0, Math.min(1, pad.position_ms / pad.duration_ms)) : 0;
    const prev = prevRuntime[pad.pad_id];
    next[pad.pad_id] = {
      isPlaying: true,
      progress,
      startedAtMs: nowPerfMs - pad.position_ms,
      triggerNonce: prev?.isPlaying ? prev.triggerNonce : (prev?.triggerNonce ?? 0) + 1,
    };
  }
  return next;
}

export interface UseDeckSocketOptions {
  enabled?: boolean;
}

export interface UseDeckSocketResult {
  connectionStatus: SocketConnectionStatus;
  isOffline: boolean;
  hasSyncedOnce: boolean;
  profiles: BoardProfile[];
  activeProfileId: string;
  activeBoardId: string;
  busStates: BusGainState[];
  autoDuckingEnabled: boolean;
  padRuntime: Record<string, MobilePadRuntime>;
  audioHealth: AudioHealthState;
  clipModalOpen: boolean;
  clipPreview: ClipPreviewData | null;
  clipStatus: ClipFlowStatus;
  clipError: string | null;
  subscribeVuLevels: (listener: VuLevelsListener) => () => void;
  sendCommand: (command: ClientCommand) => boolean;
  triggerPad: (padId: string) => void;
  releasePad: (padId: string) => void;
  panicStopAll: () => void;
  completeLocalPlayback: (padId: string) => void;
  setBusGain: (bus: BusId, gainDb: number, muted: boolean) => void;
  requestClipSnapshot: (durationMs?: number) => void;
  saveAndPlayClip: (params: {
    startMs: number;
    endMs: number;
    title: string;
    boardId: string;
  }) => void;
  closeClipper: () => void;
  reconnectNow: () => void;
}

export function useDeckSocket(options: UseDeckSocketOptions = {}): UseDeckSocketResult {
  const { enabled = true } = options;

  const [connectionStatus, setConnectionStatus] = useState<SocketConnectionStatus>(() => {
    if (!enabled) return 'connected';
    const token = resolveSessionToken(
      typeof window !== 'undefined' ? window.location.search : '',
      typeof window !== 'undefined' ? window.sessionStorage : null,
    );
    return token ? 'connecting' : 'no_token';
  });
  const [isOffline, setIsOffline] = useState<boolean>(() => {
    if (!enabled || typeof navigator === 'undefined') return false;
    return navigator.onLine === false;
  });
  const [hasSyncedOnce, setHasSyncedOnce] = useState(false);
  const [profiles, setProfiles] = useState<BoardProfile[]>([]);
  const [activeProfileId, setActiveProfileId] = useState('');
  const [activeBoardId, setActiveBoardId] = useState('');
  const [busStates, setBusStates] = useState<BusGainState[]>(DEFAULT_BUS_STATES);
  const [autoDuckingEnabled, setAutoDuckingEnabled] = useState(true);
  const [padRuntime, setPadRuntime] = useState<Record<string, MobilePadRuntime>>({});
  const [audioHealth, setAudioHealth] = useState<AudioHealthState>(DEFAULT_AUDIO_HEALTH);

  const [clipModalOpen, setClipModalOpen] = useState(false);
  const [clipPreview, setClipPreview] = useState<ClipPreviewData | null>(null);
  const [clipStatus, setClipStatus] = useState<ClipFlowStatus>('idle');
  const [clipError, setClipError] = useState<string | null>(null);

  const wsRef = useRef<WebSocket | null>(null);
  const tokenRef = useRef<string | null>(null);
  const profilesRef = useRef<BoardProfile[]>([]);
  profilesRef.current = profiles;

  const vuListenersRef = useRef<Set<VuLevelsListener>>(new Set());
  const reconnectAttemptRef = useRef(0);
  const reconnectTimerRef = useRef<number | null>(null);
  const heartbeatTimerRef = useRef<number | null>(null);
  const lastMessageAtRef = useRef<number>(Date.now());
  const disposedRef = useRef(false);
  const wakeLockRef = useRef<WakeLockSentinel | null>(null);
  const pairingExchangeRef = useRef<Promise<string | null> | null>(null);

  const clipTimeoutRef = useRef<number | null>(null);
  const pendingSavePlayRef = useRef<PendingSavePlayIntent | null>(null);

  const clearClipTimeout = useCallback(() => {
    if (clipTimeoutRef.current !== null) {
      window.clearTimeout(clipTimeoutRef.current);
      clipTimeoutRef.current = null;
    }
  }, []);

  const clearTimers = useCallback(() => {
    if (reconnectTimerRef.current !== null) {
      window.clearTimeout(reconnectTimerRef.current);
      reconnectTimerRef.current = null;
    }
    if (heartbeatTimerRef.current !== null) {
      window.clearInterval(heartbeatTimerRef.current);
      heartbeatTimerRef.current = null;
    }
  }, []);

  const requestWakeLock = useCallback(async () => {
    if (!enabled) return;
    if (typeof document === 'undefined' || document.visibilityState !== 'visible') return;
    if (typeof navigator === 'undefined' || !('wakeLock' in navigator)) return;
    if (wakeLockRef.current && !wakeLockRef.current.released) return;
    try {
      const sentinel = await navigator.wakeLock.request('screen');
      wakeLockRef.current = sentinel;
      sentinel.addEventListener('release', () => {
        if (wakeLockRef.current === sentinel) {
          wakeLockRef.current = null;
        }
      });
    } catch {
      // Screen WakeLock may be denied on low-battery or non-HTTPS contexts
    }
  }, [enabled]);

  const releaseWakeLock = useCallback(() => {
    const sentinel = wakeLockRef.current;
    wakeLockRef.current = null;
    if (sentinel && !sentinel.released) {
      sentinel.release().catch(() => {});
    }
  }, []);

  const sendCommand = useCallback((cmd: ClientCommand): boolean => {
    const ws = wsRef.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    try {
      ws.send(JSON.stringify(cmd));
      return true;
    } catch {
      return false;
    }
  }, []);

  const subscribeVuLevels = useCallback((listener: VuLevelsListener) => {
    vuListenersRef.current.add(listener);
    return () => {
      vuListenersRef.current.delete(listener);
    };
  }, []);

  const triggerPad = useCallback(
    (padId: string) => {
      // Dispatch immediately for <15 ms audio trigger latency before any UI state work
      sendCommand({ type: 'TriggerPad', pad_id: padId });

      const now = performance.now();
      let targetChoke: string | undefined;
      let matchedPad: SoundPad | undefined;

      for (const profile of profilesRef.current) {
        for (const board of profile.boards) {
          const found = board.pads.find((p) => p.id === padId);
          if (found) {
            matchedPad = found;
            targetChoke = found.choke_group;
            break;
          }
        }
        if (matchedPad) break;
      }

      setPadRuntime((prev) => {
        const next: Record<string, MobilePadRuntime> = { ...prev };
        const current = prev[padId];

        if (matchedPad && (matchedPad.mode === 'Toggle' || matchedPad.mode === 'Loop') && current?.isPlaying) {
          next[padId] = {
            isPlaying: false,
            progress: 0,
            startedAtMs: undefined,
            triggerNonce: current.triggerNonce,
          };
          return next;
        }

        if (targetChoke) {
          for (const profile of profilesRef.current) {
            for (const board of profile.boards) {
              for (const p of board.pads) {
                if (p.id !== padId && p.choke_group === targetChoke && next[p.id]?.isPlaying) {
                  next[p.id] = {
                    isPlaying: false,
                    progress: 0,
                    startedAtMs: undefined,
                    triggerNonce: next[p.id].triggerNonce,
                  };
                }
              }
            }
          }
        }

        next[padId] = {
          isPlaying: true,
          progress: 0,
          startedAtMs: now,
          triggerNonce: (current?.triggerNonce ?? 0) + 1,
        };
        return next;
      });
    },
    [sendCommand],
  );

  const releasePad = useCallback(
    (padId: string) => {
      sendCommand({ type: 'ReleasePad', pad_id: padId });
      setPadRuntime((prev) => {
        const cur = prev[padId];
        if (!cur?.isPlaying) return prev;
        return {
          ...prev,
          [padId]: {
            isPlaying: false,
            progress: 0,
            startedAtMs: undefined,
            triggerNonce: cur.triggerNonce,
          },
        };
      });
    },
    [sendCommand],
  );

  const panicStopAll = useCallback(() => {
    sendCommand({ type: 'PanicStopAll' });
    setPadRuntime((prev) => {
      const next: Record<string, MobilePadRuntime> = {};
      for (const [id, entry] of Object.entries(prev)) {
        next[id] = {
          isPlaying: false,
          progress: 0,
          startedAtMs: undefined,
          triggerNonce: entry.triggerNonce,
        };
      }
      return next;
    });
  }, [sendCommand]);

  const completeLocalPlayback = useCallback((padId: string) => {
    setPadRuntime((prev) => {
      const cur = prev[padId];
      if (!cur?.isPlaying) return prev;
      return {
        ...prev,
        [padId]: {
          isPlaying: false,
          progress: 0,
          startedAtMs: undefined,
          triggerNonce: cur.triggerNonce,
        },
      };
    });
  }, []);

  const setBusGain = useCallback(
    (bus: BusId, gainDb: number, muted: boolean) => {
      sendCommand({ type: 'SetBusGain', bus, gain_db: gainDb, muted });
      setBusStates((prev) =>
        prev.map((entry) => (entry.bus === bus ? { ...entry, gain_db: gainDb, muted } : entry)),
      );
    },
    [sendCommand],
  );

  const requestClipSnapshot = useCallback(
    (durationMs = 10000) => {
      clearClipTimeout();
      pendingSavePlayRef.current = null;
      setClipModalOpen(true);

      const sent = sendCommand({ type: 'RequestClipSnapshot', duration_ms: durationMs });
      if (!sent) {
        setClipStatus('error');
        setClipError('Desktop WebSocket is disconnected. Reconnect to capture loopback audio.');
        return;
      }

      setClipStatus('loading');
      setClipError(null);
      clipTimeoutRef.current = window.setTimeout(() => {
        setClipStatus('error');
        setClipError('Timed out waiting for 10s loopback snapshot from KlipDeck Desktop.');
      }, CLIP_REQUEST_TIMEOUT_MS);
    },
    [clearClipTimeout, sendCommand],
  );

  const saveAndPlayClip = useCallback(
    ({
      startMs,
      endMs,
      title,
      boardId,
    }: {
      startMs: number;
      endMs: number;
      title: string;
      boardId: string;
    }) => {
      clearClipTimeout();
      const safeTitle = title.trim() || 'Friend Clip';
      if (!boardId) {
        setClipStatus('error');
        setClipError('No active board selected on desktop. Create or select a board first.');
        return;
      }

      const intent: PendingSavePlayIntent = {
        boardId,
        title: safeTitle,
        prevPadIds: collectAllPadIds(profilesRef.current),
        createdAtMs: Date.now(),
      };
      pendingSavePlayRef.current = intent;

      const sent = sendCommand({
        type: 'SaveTrimmedClip',
        start_ms: Math.max(0, Math.round(startMs)),
        end_ms: Math.max(1, Math.round(endMs)),
        title: safeTitle,
        board_id: boardId,
      });

      if (!sent) {
        pendingSavePlayRef.current = null;
        setClipStatus('error');
        setClipError('WebSocket disconnected before saving clip. Reconnect and retry.');
        return;
      }

      setClipStatus('saving');
      setClipError(null);
      clipTimeoutRef.current = window.setTimeout(() => {
        if (pendingSavePlayRef.current === intent) {
          pendingSavePlayRef.current = null;
          setClipStatus('error');
          setClipError('Timed out waiting for saved pad sync from KlipDeck Desktop.');
        }
      }, CLIP_REQUEST_TIMEOUT_MS);
    },
    [clearClipTimeout, sendCommand],
  );

  const closeClipper = useCallback(() => {
    clearClipTimeout();
    pendingSavePlayRef.current = null;
    setClipModalOpen(false);
    setClipPreview(null);
    setClipStatus('idle');
    setClipError(null);
  }, [clearClipTimeout]);

  const connectSocket = useCallback(
    async (forceFresh = false) => {
      if (!enabled || disposedRef.current) return;

      const { urlToken, cleanRelativeUrl } = stripUrlQueryToken(window.location);
      if (urlToken) {
        try {
          window.history.replaceState({}, '', cleanRelativeUrl);
        } catch {
          // Ignore History API restrictions
        }
        if (!pairingExchangeRef.current) {
          pairingExchangeRef.current = exchangeBootstrapToken(
            urlToken,
            window.sessionStorage,
          ).finally(() => {
            pairingExchangeRef.current = null;
          });
        }
        const exchanged = await pairingExchangeRef.current;
        if (disposedRef.current) return;
        if (exchanged) {
          tokenRef.current = exchanged;
        } else {
          tokenRef.current = null;
          setConnectionStatus('no_token');
          return;
        }
      }

      const token =
        tokenRef.current ?? resolveSessionToken(window.location.search, window.sessionStorage);
      tokenRef.current = token;
      if (!token) {
        setConnectionStatus('no_token');
        return;
      }

      const existing = wsRef.current;
      if (existing && (existing.readyState === WebSocket.OPEN || existing.readyState === WebSocket.CONNECTING)) {
        if (!forceFresh) return;
        try {
          existing.close(1000, 'resync');
        } catch {
          // Ignore close errors
        }
      }

      clearTimers();
      setConnectionStatus(reconnectAttemptRef.current > 0 ? 'reconnecting' : 'connecting');

      const url = buildDeckWebSocketUrl(window.location, token);
      const ws = new WebSocket(url);
      wsRef.current = ws;

      ws.onopen = () => {
        if (wsRef.current !== ws || disposedRef.current) {
          ws.close();
          return;
        }
        reconnectAttemptRef.current = 0;
        lastMessageAtRef.current = Date.now();
        setIsOffline(false);
        setConnectionStatus('connected');
        void requestWakeLock();
      };

      ws.onmessage = (messageEvent) => {
        if (wsRef.current !== ws || disposedRef.current) return;
        lastMessageAtRef.current = Date.now();

        if (typeof messageEvent.data !== 'string') return;
        let event: ServerEvent;
        try {
          event = JSON.parse(messageEvent.data) as ServerEvent;
        } catch {
          return;
        }

        switch (event.type) {
          case 'VuLevels': {
            // Isolate 20 Hz telemetry to registered mixer subscribers so PadGrid never re-renders
            vuListenersRef.current.forEach((listener) => {
              listener(event);
            });
            break;
          }
          case 'StateSync': {
            setProfiles(event.profiles);
            setActiveProfileId(event.active_profile_id);
            setActiveBoardId(event.active_board_id);
            setBusStates(event.bus_states.length > 0 ? event.bus_states : DEFAULT_BUS_STATES);
            setAutoDuckingEnabled(event.auto_ducking_enabled);
            setHasSyncedOnce(true);

            const nowPerf = performance.now();
            setPadRuntime((prev) => mapActivePadsToRuntime(event.active_pads, prev, nowPerf));

            const pending = pendingSavePlayRef.current;
            if (pending) {
              const savedPad = findSavedClipPad(event.profiles, pending);
              if (savedPad) {
                pendingSavePlayRef.current = null;
                clearClipTimeout();
                setClipModalOpen(false);
                setClipPreview(null);
                setClipStatus('idle');
                setClipError(null);

                // Tap 3 completion: trigger new pad immediately after StateSync arrival
                sendCommand({ type: 'TriggerPad', pad_id: savedPad.id });
                triggerTactileHaptic(12);
                setPadRuntime((prev) => ({
                  ...prev,
                  [savedPad.id]: {
                    isPlaying: true,
                    progress: 0,
                    startedAtMs: performance.now(),
                    triggerNonce: (prev[savedPad.id]?.triggerNonce ?? 0) + 1,
                  },
                }));
              }
            }
            break;
          }
          case 'PadProgress': {
            const nowPerf = performance.now();
            setPadRuntime((prev) => {
              const current = prev[event.pad_id];
              if (!event.is_playing) {
                if (!current?.isPlaying) return prev;
                return {
                  ...prev,
                  [event.pad_id]: {
                    isPlaying: false,
                    progress: 0,
                    startedAtMs: undefined,
                    triggerNonce: current.triggerNonce,
                  },
                };
              }

              const progress =
                event.duration_ms > 0
                  ? Math.max(0, Math.min(1, event.position_ms / event.duration_ms))
                  : 0;
              const isFreshStart = !current?.isPlaying;
              return {
                ...prev,
                [event.pad_id]: {
                  isPlaying: true,
                  progress,
                  startedAtMs: nowPerf - event.position_ms,
                  triggerNonce: isFreshStart
                    ? (current?.triggerNonce ?? 0) + 1
                    : current.triggerNonce,
                },
              };
            });
            break;
          }
          case 'ClipPreviewReady': {
            clearClipTimeout();
            setClipPreview({
              clipId: event.clip_id,
              durationMs: event.duration_ms,
              peakWaveform: event.peak_waveform,
              sampleRateHz: event.sample_rate_hz,
            });
            setClipModalOpen(true);
            setClipStatus(
              event.duration_ms <= 0 || event.peak_waveform.length === 0 ? 'empty' : 'idle',
            );
            setClipError(null);
            break;
          }
          case 'AudioHealthStatus': {
            setAudioHealth({
              silentZeroMicDetected: event.silent_zero_mic_detected,
              watchdogState: event.watchdog_state,
              sampleRateHz: event.sample_rate_hz,
              inputDeviceName: event.input_device_name,
              outputDeviceName: event.output_device_name,
              virtualMicName: event.virtual_mic_name,
              errorMessage: event.error_message,
            });
            break;
          }
        }
      };

      ws.onerror = () => {
        if (wsRef.current !== ws || disposedRef.current) return;
        setConnectionStatus('error');
      };

      ws.onclose = () => {
        if (wsRef.current !== ws) return;
        wsRef.current = null;
        if (disposedRef.current || !enabled) return;

        if (heartbeatTimerRef.current !== null) {
          window.clearInterval(heartbeatTimerRef.current);
          heartbeatTimerRef.current = null;
        }

        const attempt = reconnectAttemptRef.current;
        reconnectAttemptRef.current += 1;
        const delayMs = computeReconnectDelayMs(attempt);
        setConnectionStatus(attempt >= 2 ? 'error' : 'reconnecting');

        reconnectTimerRef.current = window.setTimeout(() => {
          void connectSocket(false);
        }, delayMs);
      };

      heartbeatTimerRef.current = window.setInterval(() => {
        if (wsRef.current !== ws || disposedRef.current) return;
        if (ws.readyState === WebSocket.OPEN) {
          const idleMs = Date.now() - lastMessageAtRef.current;
          if (idleMs > HEARTBEAT_STALE_TIMEOUT_MS) {
            try {
              ws.close(4000, 'heartbeat_timeout');
            } catch {
              // Ignore close errors
            }
          }
        }
      }, HEARTBEAT_CHECK_INTERVAL_MS);
    },
    [clearClipTimeout, clearTimers, enabled, requestWakeLock, sendCommand],
  );

  const reconnectNow = useCallback(() => {
    reconnectAttemptRef.current = 0;
    void connectSocket(true);
  }, [connectSocket]);

  useEffect(() => {
    if (!enabled) return;
    disposedRef.current = false;
    void connectSocket(false);
    void requestWakeLock();

    const handleVisibilityChange = () => {
      if (document.visibilityState !== 'visible') return;
      void requestWakeLock();
      reconnectAttemptRef.current = 0;

      const ws = wsRef.current;
      const stale = Date.now() - lastMessageAtRef.current > VISIBILITY_RESYNC_THRESHOLD_MS;
      if (!ws || ws.readyState !== WebSocket.OPEN || stale) {
        void connectSocket(true);
      }
    };

    const handleOnline = () => {
      setIsOffline(false);
      reconnectAttemptRef.current = 0;
      void connectSocket(true);
    };

    const handleOffline = () => {
      setIsOffline(true);
      setConnectionStatus('reconnecting');
    };

    document.addEventListener('visibilitychange', handleVisibilityChange);
    window.addEventListener('online', handleOnline);
    window.addEventListener('offline', handleOffline);

    return () => {
      disposedRef.current = true;
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      window.removeEventListener('online', handleOnline);
      window.removeEventListener('offline', handleOffline);
      clearTimers();
      clearClipTimeout();
      releaseWakeLock();

      const ws = wsRef.current;
      wsRef.current = null;
      if (ws) {
        try {
          ws.close(1000, 'unmount');
        } catch {
          // Ignore close errors
        }
      }
    };
  }, [clearClipTimeout, clearTimers, connectSocket, enabled, releaseWakeLock, requestWakeLock]);

  return {
    connectionStatus,
    isOffline,
    hasSyncedOnce,
    profiles,
    activeProfileId,
    activeBoardId,
    busStates,
    autoDuckingEnabled,
    padRuntime,
    audioHealth,
    clipModalOpen,
    clipPreview,
    clipStatus,
    clipError,
    subscribeVuLevels,
    sendCommand,
    triggerPad,
    releasePad,
    panicStopAll,
    completeLocalPlayback,
    setBusGain,
    requestClipSnapshot,
    saveAndPlayClip,
    closeClipper,
    reconnectNow,
  };
}
