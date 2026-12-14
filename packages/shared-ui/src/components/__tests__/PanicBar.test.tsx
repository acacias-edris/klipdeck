// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PanicBar } from '../PanicBar';

describe('PanicBar', () => {
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it('renders singular and plural active voice counters and updates active indicator dot', () => {
    const { container, rerender } = render(
      <PanicBar activeVoices={0} onPanicStop={vi.fn()} />,
    );

    expect(screen.getByText('0 ACTIVE VOICES')).toBeTruthy();
    const idleDot = container.querySelector('[aria-hidden="true"]');
    expect(idleDot?.className).not.toContain('dotActive');

    rerender(<PanicBar activeVoices={1} onPanicStop={vi.fn()} />);
    expect(screen.getByText('1 ACTIVE VOICE')).toBeTruthy();
    expect(idleDot?.className).toContain('dotActive');

    rerender(<PanicBar activeVoices={4} onPanicStop={vi.fn()} />);
    expect(screen.getByText('4 ACTIVE VOICES')).toBeTruthy();
    expect(idleDot?.className).toContain('dotActive');
  });

  it('dispatches onPanicStop synchronously before animation and clears panicking state after 150ms', () => {
    vi.useFakeTimers();
    const order: string[] = [];

    render(
      <PanicBar
        activeVoices={2}
        onPanicStop={() => order.push('stop')}
        onPanicAnimationStart={() => order.push('animate')}
      />,
    );

    const region = screen.getByRole('region', { name: /Emergency audio stop/i });
    const panicBtn = screen.getByRole('button', { name: /PANIC STOP ALL/i });

    expect(region.getAttribute('data-panicking')).toBe('false');
    fireEvent.click(panicBtn);

    expect(order).toEqual(['stop', 'animate']);
    expect(region.getAttribute('data-panicking')).toBe('true');

    act(() => {
      vi.advanceTimersByTime(150);
    });

    expect(region.getAttribute('data-panicking')).toBe('false');
  });

  it('keeps PANIC STOP ALL clickable in idle state (0 active voices) and respects compact shortcut hiding', () => {
    const onPanicStop = vi.fn();
    const { rerender } = render(
      <PanicBar activeVoices={0} shortcutHint="CTRL+SHIFT+X" onPanicStop={onPanicStop} />,
    );

    expect(screen.getByText('KEY: CTRL+SHIFT+X')).toBeTruthy();
    const panicBtn = screen.getByRole('button', { name: /PANIC STOP ALL/i }) as HTMLButtonElement;
    expect(panicBtn.disabled).toBe(false);

    fireEvent.click(panicBtn);
    expect(onPanicStop).toHaveBeenCalledTimes(1);

    rerender(
      <PanicBar
        activeVoices={0}
        shortcutHint="CTRL+SHIFT+X"
        compact
        onPanicStop={onPanicStop}
      />,
    );
    expect(screen.queryByText('KEY: CTRL+SHIFT+X')).toBeNull();
    expect(screen.getByRole('region', { name: /Emergency audio stop/i }).className).toContain(
      'compact',
    );
  });
});
