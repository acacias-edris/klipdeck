// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { PadButton } from '../PadButton';

describe('PadButton', () => {
  afterEach(() => {
    cleanup();
  });

  it('handles Hold press and release via pointer and keyboard without double-firing', () => {
    const onTrigger = vi.fn();
    const onRelease = vi.fn();

    render(
      <PadButton
        id="pad-hold"
        title="Siren"
        mode="Hold"
        lufs={-14.0}
        durationSec={3.0}
        onTrigger={onTrigger}
        onRelease={onRelease}
      />,
    );

    const button = screen.getByRole('button', { name: /Siren, HOLD, 3\.0s/i });

    // Pointer press & release
    fireEvent.pointerDown(button);
    expect(onTrigger).toHaveBeenCalledTimes(1);
    expect(onTrigger).toHaveBeenCalledWith('pad-hold');

    fireEvent.pointerUp(button);
    expect(onRelease).toHaveBeenCalledTimes(1);
    expect(onRelease).toHaveBeenCalledWith('pad-hold');

    // Subsequent pointerLeave / click should not re-trigger or double-release
    fireEvent.pointerLeave(button);
    fireEvent.click(button);
    expect(onTrigger).toHaveBeenCalledTimes(1);
    expect(onRelease).toHaveBeenCalledTimes(1);

    // Pointer leave while held releases cleanly
    fireEvent.pointerDown(button);
    fireEvent.pointerLeave(button);
    expect(onTrigger).toHaveBeenCalledTimes(2);
    expect(onRelease).toHaveBeenCalledTimes(2);

    // Keyboard Space press (ignoring key repeat) and release
    fireEvent.keyDown(button, { key: ' ', repeat: false });
    fireEvent.keyDown(button, { key: ' ', repeat: true });
    expect(onTrigger).toHaveBeenCalledTimes(3);

    fireEvent.keyUp(button, { key: ' ' });
    expect(onRelease).toHaveBeenCalledTimes(3);
  });

  it('handles OneShot and Toggle triggers and reflects Toggle aria-pressed state', () => {
    const onTrigger = vi.fn();

    const { rerender } = render(
      <PadButton
        id="pad-oneshot"
        title="Rimshot"
        mode="OneShot"
        lufs={-14.0}
        durationSec={0.8}
        isPlaying={false}
        onTrigger={onTrigger}
      />,
    );

    const oneShotBtn = screen.getByRole('button', { name: /Rimshot, 1-SHOT, 0\.8s/i });
    fireEvent.pointerDown(oneShotBtn);
    expect(onTrigger).not.toHaveBeenCalled();

    fireEvent.click(oneShotBtn);
    expect(onTrigger).toHaveBeenCalledTimes(1);
    expect(onTrigger).toHaveBeenCalledWith('pad-oneshot');

    rerender(
      <PadButton
        id="pad-toggle"
        title="Lo-Fi Bed"
        mode="Toggle"
        bus="ambience"
        lufs={-14.0}
        durationSec={65}
        isPlaying={true}
        onTrigger={onTrigger}
      />,
    );

    const toggleBtn = screen.getByRole('button', { name: /Lo-Fi Bed, TOGGLE, 1:05/i });
    expect(toggleBtn.getAttribute('aria-pressed')).toBe('true');
    expect(toggleBtn.getAttribute('data-playing')).toBe('true');

    fireEvent.click(toggleBtn);
    expect(onTrigger).toHaveBeenCalledTimes(2);
    expect(onTrigger).toHaveBeenLastCalledWith('pad-toggle');

    rerender(
      <PadButton
        id="pad-toggle"
        title="Lo-Fi Bed"
        mode="Toggle"
        bus="ambience"
        lufs={-14.0}
        durationSec={65}
        isPlaying={false}
        onTrigger={onTrigger}
      />,
    );
    expect(toggleBtn.getAttribute('aria-pressed')).toBe('false');
    expect(toggleBtn.getAttribute('data-playing')).toBe('false');
  });

  it('displays LUFS warning badge when loudness deviates > 0.5 LU from -14.0 LUFS', () => {
    const { rerender } = render(
      <PadButton
        id="pad-loud"
        title="Airhorn"
        mode="OneShot"
        lufs={-11.2}
        durationSec={1.5}
        chokeGroup="stingers"
      />,
    );

    expect(screen.getByText('-11.2 LUFS')).toBeTruthy();
    expect(screen.queryByText('stingers')).toBeNull();

    rerender(
      <PadButton
        id="pad-quiet"
        title="Airhorn"
        mode="OneShot"
        lufs={-16.8}
        durationSec={1.5}
        chokeGroup="stingers"
      />,
    );
    expect(screen.getByText('-16.8 LUFS')).toBeTruthy();

    rerender(
      <PadButton
        id="pad-norm"
        title="Airhorn"
        mode="OneShot"
        lufs={-14.3}
        durationSec={1.5}
        chokeGroup="stingers"
      />,
    );
    expect(screen.queryByText(/LUFS/i)).toBeNull();
    expect(screen.getByText('stingers')).toBeTruthy();
  });

  it('exposes accessible labels including title, mode label, duration, and hit-flash state', () => {
    const { rerender } = render(
      <PadButton
        id="pad-a11y"
        title="Victory Fanfare"
        mode="Restart"
        lufs={-14.0}
        durationSec={2.45}
        hotkey="F1"
        isPlaying={false}
        triggerNonce={0}
      />,
    );

    const btn = screen.getByRole('button', { name: 'Victory Fanfare, RESTART, 2.5s' });
    expect(btn.getAttribute('aria-pressed')).toBe('false');
    expect(btn.getAttribute('data-hit-flash')).toBe('none');
    expect(screen.getByText('F1')).toBeTruthy();

    rerender(
      <PadButton
        id="pad-a11y"
        title="Victory Fanfare"
        mode="Restart"
        lufs={-14.0}
        durationSec={2.45}
        hotkey="F1"
        isPlaying={true}
        startedAtMs={100}
        triggerNonce={1}
      />,
    );

    expect(btn.getAttribute('aria-pressed')).toBe('true');
    expect(btn.getAttribute('data-hit-flash')).toBe('odd');
  });

  it('dims the pad hotkey badge when global shortcuts are paused', () => {
    const { rerender } = render(
      <PadButton
        id="pad-hk"
        title="Airhorn"
        mode="OneShot"
        lufs={-14.0}
        durationSec={1.2}
        hotkey="Ctrl+Alt+1"
        hotkeyDimmed={false}
      />,
    );

    const activeBadge = screen.getByText('CTRL+ALT+1');
    expect(activeBadge.getAttribute('data-hotkey-dimmed')).toBe('false');

    rerender(
      <PadButton
        id="pad-hk"
        title="Airhorn"
        mode="OneShot"
        lufs={-14.0}
        durationSec={1.2}
        hotkey="Ctrl+Alt+1"
        hotkeyDimmed={true}
      />,
    );

    const dimmedBadge = screen.getByText('CTRL+ALT+1');
    expect(dimmedBadge.getAttribute('data-hotkey-dimmed')).toBe('true');
    expect(dimmedBadge.getAttribute('title')).toMatch(/paused/i);
  });
});
