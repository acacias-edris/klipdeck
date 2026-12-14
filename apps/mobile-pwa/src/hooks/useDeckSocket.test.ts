import { describe, expect, it } from 'vitest';
import type { BoardProfile } from '@klipdeck/shared-ui';
import {
  SESSION_TOKEN_STORAGE_KEY,
  buildDeckWebSocketUrl,
  collectAllPadIds,
  computeReconnectDelayMs,
  exchangeBootstrapToken,
  findSavedClipPad,
  resolveSessionToken,
  stripUrlQueryToken,
} from './useDeckSocket';

function createMemoryStorage() {
  const store = new Map<string, string>();
  return {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value);
    },
    removeItem: (key: string) => {
      store.delete(key);
    },
  };
}

describe('useDeckSocket helpers', () => {
  it('extracts ?token= from URL, persists in sessionStorage, and falls back to stored token', () => {
    const storage = createMemoryStorage();

    const first = resolveSessionToken('?token=abc123token&foo=1', storage);
    expect(first).toBe('abc123token');
    expect(storage.getItem(SESSION_TOKEN_STORAGE_KEY)).toBe('abc123token');

    const second = resolveSessionToken('', storage);
    expect(second).toBe('abc123token');

    const emptyStorage = createMemoryStorage();
    expect(resolveSessionToken('', emptyStorage)).toBeNull();
  });

  it('builds ws:// on http: and wss:// on https: with encoded token', () => {
    expect(
      buildDeckWebSocketUrl({ protocol: 'http:', host: '192.168.1.42:47821' }, 'tok+1/2'),
    ).toBe('ws://192.168.1.42:47821/ws?token=tok%2B1%2F2');

    expect(
      buildDeckWebSocketUrl({ protocol: 'https:', host: 'klipdeck.local:47821' }, 'deadbeef'),
    ).toBe('wss://klipdeck.local:47821/ws?token=deadbeef');
  });

  it('computes capped exponential backoff delays', () => {
    expect(computeReconnectDelayMs(0)).toBe(500);
    expect(computeReconnectDelayMs(1)).toBe(1000);
    expect(computeReconnectDelayMs(2)).toBe(2000);
    expect(computeReconnectDelayMs(10)).toBe(15000);
  });

  it('detects newly saved clip pad in StateSync for Tap 3 immediate trigger', () => {
    const baseProfiles: BoardProfile[] = [
      {
        id: 'prof-1',
        name: 'Default',
        description: '',
        auto_ducking_enabled: true,
        ducking_attenuation_db: -10,
        ptt_enabled: false,
        boards: [
          {
            id: 'board-1',
            profile_id: 'prof-1',
            name: 'Main',
            sort_order: 0,
            pads: [
              {
                id: 'pad-existing',
                board_id: 'board-1',
                title: 'Airhorn',
                file_path: 'airhorn.wav',
                mode: 'OneShot',
                bus: 'sfx',
                category: 'stinger',
                lufs_gain_db: 0,
                measured_lufs: -14,
                user_gain_db: 0,
                duration_ms: 1400,
                peak_waveform: [0.5, 0.8],
                tags: [],
                sort_order: 0,
              },
            ],
          },
        ],
      },
    ];

    const prevIds = collectAllPadIds(baseProfiles);
    const updatedProfiles: BoardProfile[] = [
      {
        ...baseProfiles[0],
        boards: [
          {
            ...baseProfiles[0].boards[0],
            pads: [
              ...baseProfiles[0].boards[0].pads,
              {
                id: 'pad-clipped-99',
                board_id: 'board-1',
                title: 'Clutch Laugh',
                file_path: 'clutch.wav',
                mode: 'OneShot',
                bus: 'sfx',
                category: 'reaction',
                lufs_gain_db: 0,
                measured_lufs: -14,
                user_gain_db: 0,
                duration_ms: 3200,
                peak_waveform: [0.4, 0.9],
                tags: [],
                sort_order: 1,
              },
            ],
          },
        ],
      },
    ];

    const found = findSavedClipPad(updatedProfiles, {
      boardId: 'board-1',
      title: 'Clutch Laugh',
      prevPadIds: prevIds,
      createdAtMs: Date.now(),
    });
    expect(found?.id).toBe('pad-clipped-99');
  });

  it('strips ?token= from URL and exchanges bootstrap token for per-device credential', async () => {
    const stripped = stripUrlQueryToken({
      pathname: '/',
      search: '?token=bootstrap123&view=compact',
      hash: '#deck',
    });
    expect(stripped.urlToken).toBe('bootstrap123');
    expect(stripped.cleanRelativeUrl).toBe('/?view=compact#deck');

    const storage = createMemoryStorage();
    const mockFetch = (async () =>
      new Response(JSON.stringify({ verified: true, token: 'per_device_xyz', device_id: 'dev-1' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })) as typeof fetch;

    const exchanged = await exchangeBootstrapToken('bootstrap123', storage, mockFetch);
    expect(exchanged).toBe('per_device_xyz');
    expect(storage.getItem(SESSION_TOKEN_STORAGE_KEY)).toBe('per_device_xyz');

    const deniedFetch = (async () =>
      new Response(JSON.stringify({ error: 'unauthorized' }), { status: 401 })) as typeof fetch;
    expect(await exchangeBootstrapToken('stale', storage, deniedFetch)).toBeNull();
    expect(storage.getItem(SESSION_TOKEN_STORAGE_KEY)).toBeNull();
  });
});
