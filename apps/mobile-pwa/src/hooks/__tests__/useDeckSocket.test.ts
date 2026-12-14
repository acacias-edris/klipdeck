// @vitest-environment jsdom
import { act, createElement, useEffect } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ServerEvent } from '@klipdeck/shared-ui';
import {
  MAX_RECONNECT_DELAY_MS,
  SESSION_TOKEN_STORAGE_KEY,
  VISIBILITY_RESYNC_THRESHOLD_MS,
  buildDeckWebSocketUrl,
  computeReconnectDelayMs,
  resolveSessionToken,
  useDeckSocket,
  type UseDeckSocketResult,
} from '../useDeckSocket';

class MockWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  static instances: MockWebSocket[] = [];

  readonly url: string;
  readyState: number = MockWebSocket.CONNECTING;
  sent: string[] = [];
  closeCalls: Array<{ code?: number; reason?: string }> = [];

  onopen: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    MockWebSocket.instances.push(this);
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(code?: number, reason?: string): void {
    this.closeCalls.push({ code, reason });
    this.readyState = MockWebSocket.CLOSED;
  }

  simulateOpen(): void {
    this.readyState = MockWebSocket.OPEN;
    this.onopen?.(new Event('open'));
  }

  simulateMessage(payload: ServerEvent): void {
    this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(payload) }));
  }

  simulateClose(code = 1006, reason = ''): void {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.({ code, reason } as CloseEvent);
  }
}

function mountUseDeckSocket() {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root: Root = createRoot(container);
  let latest: UseDeckSocketResult | null = null;

  function Harness() {
    const result = useDeckSocket({ enabled: true });
    useEffect(() => {
      latest = result;
    });
    latest = result;
    return null;
  }

  act(() => {
    root.render(createElement(Harness));
  });

  return {
    getCurrent: () => {
      if (!latest) {
        throw new Error('useDeckSocket did not render');
      }
      return latest;
    },
    unmount: () => {
      act(() => {
        root.unmount();
      });
      container.remove();
    },
  };
}

describe('useDeckSocket', () => {
  let visibilityStateValue: DocumentVisibilityState = 'visible';

  beforeEach(() => {
    (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
      true;
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-14T12:00:00Z'));

    MockWebSocket.instances = [];
    vi.stubGlobal('WebSocket', MockWebSocket);
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(
          JSON.stringify({ verified: true, token: 'per-device-256', device_id: 'dev-1' }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        ),
      ),
    );

    window.sessionStorage.clear();
    window.history.replaceState({}, '', '/');

    visibilityStateValue = 'visible';
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => visibilityStateValue,
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    document.body.innerHTML = '';
  });

  it('exchanges ?token= from URL via POST /api/pair/verify, strips URL query, persists per-device token, and falls back to stored token', async () => {
    expect(resolveSessionToken('', window.sessionStorage)).toBeNull();

    window.history.replaceState({}, '', '/?token=qr-secret-256');
    const firstMount = mountUseDeckSocket();
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(window.location.search).toBe('');
    expect(window.sessionStorage.getItem(SESSION_TOKEN_STORAGE_KEY)).toBe('per-device-256');
    expect(firstMount.getCurrent().connectionStatus).toBe('connecting');
    expect(MockWebSocket.instances).toHaveLength(1);
    expect(MockWebSocket.instances[0].url).toBe(
      buildDeckWebSocketUrl(window.location, 'per-device-256'),
    );
    firstMount.unmount();

    // Subsequent mount with clean URL must reuse persisted per-device sessionStorage token
    window.history.replaceState({}, '', '/');
    const secondMount = mountUseDeckSocket();
    expect(secondMount.getCurrent().connectionStatus).toBe('connecting');
    expect(MockWebSocket.instances).toHaveLength(2);
    expect(MockWebSocket.instances[1].url).toContain('token=per-device-256');
    secondMount.unmount();

    // With neither URL nor sessionStorage token, stays in no_token and opens no socket
    window.sessionStorage.clear();
    const thirdMount = mountUseDeckSocket();
    expect(thirdMount.getCurrent().connectionStatus).toBe('no_token');
    expect(MockWebSocket.instances).toHaveLength(2);
    thirdMount.unmount();
  });

  it('progresses reconnect backoff exponentially (500ms -> 1s -> 2s -> 4s, capped at 15s) and resets on open', () => {
    expect(computeReconnectDelayMs(0)).toBe(500);
    expect(computeReconnectDelayMs(1)).toBe(1000);
    expect(computeReconnectDelayMs(2)).toBe(2000);
    expect(computeReconnectDelayMs(3)).toBe(4000);
    expect(computeReconnectDelayMs(4)).toBe(8000);
    expect(computeReconnectDelayMs(5)).toBe(MAX_RECONNECT_DELAY_MS);
    expect(computeReconnectDelayMs(12)).toBe(MAX_RECONNECT_DELAY_MS);

    window.sessionStorage.setItem(SESSION_TOKEN_STORAGE_KEY, 'backoff-token');
    const mounted = mountUseDeckSocket();
    expect(MockWebSocket.instances).toHaveLength(1);

    // Attempt 0 -> 500 ms
    act(() => {
      MockWebSocket.instances[0].simulateClose();
    });
    expect(mounted.getCurrent().connectionStatus).toBe('reconnecting');
    act(() => {
      vi.advanceTimersByTime(499);
    });
    expect(MockWebSocket.instances).toHaveLength(1);
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(MockWebSocket.instances).toHaveLength(2);

    // Attempt 1 -> 1000 ms
    act(() => {
      MockWebSocket.instances[1].simulateClose();
    });
    expect(mounted.getCurrent().connectionStatus).toBe('reconnecting');
    act(() => {
      vi.advanceTimersByTime(999);
    });
    expect(MockWebSocket.instances).toHaveLength(2);
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(MockWebSocket.instances).toHaveLength(3);

    // Attempt 2 -> 2000 ms (status escalates to error)
    act(() => {
      MockWebSocket.instances[2].simulateClose();
    });
    expect(mounted.getCurrent().connectionStatus).toBe('error');
    act(() => {
      vi.advanceTimersByTime(1999);
    });
    expect(MockWebSocket.instances).toHaveLength(3);
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(MockWebSocket.instances).toHaveLength(4);

    // Attempt 3 -> 4000 ms
    act(() => {
      MockWebSocket.instances[3].simulateClose();
    });
    act(() => {
      vi.advanceTimersByTime(3999);
    });
    expect(MockWebSocket.instances).toHaveLength(4);
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(MockWebSocket.instances).toHaveLength(5);

    // Successful open resets backoff attempt counter back to 500 ms
    act(() => {
      MockWebSocket.instances[4].simulateOpen();
    });
    expect(mounted.getCurrent().connectionStatus).toBe('connected');

    act(() => {
      MockWebSocket.instances[4].simulateClose();
    });
    expect(mounted.getCurrent().connectionStatus).toBe('reconnecting');
    act(() => {
      vi.advanceTimersByTime(500);
    });
    expect(MockWebSocket.instances).toHaveLength(6);

    mounted.unmount();
  });

  it('triggers instant resync on visibilitychange when returning visible with stale or closed socket', () => {
    window.sessionStorage.setItem(SESSION_TOKEN_STORAGE_KEY, 'vis-token');
    const mounted = mountUseDeckSocket();
    expect(MockWebSocket.instances).toHaveLength(1);

    const ws1 = MockWebSocket.instances[0];
    act(() => {
      ws1.simulateOpen();
      ws1.simulateMessage({
        type: 'StateSync',
        profiles: [],
        active_profile_id: 'p1',
        active_board_id: 'b1',
        bus_states: [],
        auto_ducking_enabled: true,
        ducking_active: false,
        active_pads: [],
      });
    });
    expect(mounted.getCurrent().hasSyncedOnce).toBe(true);

    // Fresh socket (< VISIBILITY_RESYNC_THRESHOLD_MS) does not tear down on visibilitychange
    visibilityStateValue = 'hidden';
    act(() => {
      vi.advanceTimersByTime(500);
      visibilityStateValue = 'visible';
      document.dispatchEvent(new Event('visibilitychange'));
    });
    expect(MockWebSocket.instances).toHaveLength(1);

    // Stale open socket (> VISIBILITY_RESYNC_THRESHOLD_MS) immediately closes & resyncs
    visibilityStateValue = 'hidden';
    act(() => {
      vi.advanceTimersByTime(VISIBILITY_RESYNC_THRESHOLD_MS + 250);
      visibilityStateValue = 'visible';
      document.dispatchEvent(new Event('visibilitychange'));
    });
    expect(ws1.closeCalls).toEqual([{ code: 1000, reason: 'resync' }]);
    expect(MockWebSocket.instances).toHaveLength(2);

    // Closed socket waiting in backoff also reconnects immediately on visibilitychange
    const ws2 = MockWebSocket.instances[1];
    act(() => {
      ws2.simulateClose();
    });
    expect(mounted.getCurrent().connectionStatus).toBe('reconnecting');

    visibilityStateValue = 'hidden';
    act(() => {
      visibilityStateValue = 'visible';
      document.dispatchEvent(new Event('visibilitychange'));
    });
    expect(MockWebSocket.instances).toHaveLength(3);

    mounted.unmount();
  });
});
