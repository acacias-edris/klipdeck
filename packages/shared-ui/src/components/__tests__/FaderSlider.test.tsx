// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { FaderSlider } from '../FaderSlider';

describe('FaderSlider', () => {
  afterEach(() => {
    cleanup();
  });

  it('formats dB values cleanly for zero, positive, negative, minDb, and muted states', () => {
    const { rerender } = render(
      <FaderSlider id="sfx" label="SFX" gainDb={0} muted={false} />,
    );

    const slider = screen.getByRole('slider', { name: 'SFX gain fader' });
    expect(screen.getByText('0.0 dB')).toBeTruthy();
    expect(slider.getAttribute('aria-valuetext')).toBe('0.0 dB');

    rerender(<FaderSlider id="sfx" label="SFX" gainDb={3.5} muted={false} />);
    expect(screen.getByText('+3.5 dB')).toBeTruthy();
    expect(slider.getAttribute('aria-valuetext')).toBe('+3.5 dB');

    rerender(<FaderSlider id="sfx" label="SFX" gainDb={-12} muted={false} />);
    expect(screen.getByText('-12.0 dB')).toBeTruthy();

    rerender(<FaderSlider id="sfx" label="SFX" gainDb={-60} muted={false} />);
    expect(screen.getByText('-∞ dB')).toBeTruthy();

    rerender(<FaderSlider id="sfx" label="SFX" gainDb={-3} muted={true} />);
    expect(screen.getByText('-∞ dB')).toBeTruthy();
    expect(slider.getAttribute('aria-valuetext')).toBe('-∞ dB');
  });

  it('handles Mute and Solo toggles with accessible pressed states', () => {
    const onToggleMute = vi.fn();
    const onToggleSolo = vi.fn();

    const { rerender } = render(
      <FaderSlider
        id="ambience"
        label="Ambience"
        gainDb={-6}
        muted={false}
        solo={false}
        onToggleMute={onToggleMute}
        onToggleSolo={onToggleSolo}
      />,
    );

    const muteBtn = screen.getByRole('button', { name: 'Mute Ambience' });
    expect(muteBtn.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(muteBtn);
    expect(onToggleMute).toHaveBeenCalledTimes(1);
    expect(onToggleMute).toHaveBeenCalledWith('ambience');

    const soloBtn = screen.getByRole('button', { name: 'Solo Ambience' });
    expect(soloBtn.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(soloBtn);
    expect(onToggleSolo).toHaveBeenCalledTimes(1);
    expect(onToggleSolo).toHaveBeenCalledWith('ambience');

    rerender(
      <FaderSlider
        id="ambience"
        label="Ambience"
        gainDb={-6}
        muted={true}
        solo={true}
        showSolo={false}
        onToggleMute={onToggleMute}
        onToggleSolo={onToggleSolo}
      />,
    );

    const unmuteBtn = screen.getByRole('button', { name: 'Unmute Ambience' });
    expect(unmuteBtn.getAttribute('aria-pressed')).toBe('true');
    expect(screen.queryByRole('button', { name: /Solo Ambience/i })).toBeNull();
  });

  it('adjusts gainDb via keyboard ArrowUp, ArrowDown, PageUp/Down, Home, End, and 0', () => {
    const onChangeGainDb = vi.fn();

    const { rerender } = render(
      <FaderSlider
        id="mic"
        label="Physical Mic"
        gainDb={-6}
        minDb={-60}
        maxDb={6}
        muted={false}
        onChangeGainDb={onChangeGainDb}
      />,
    );

    const slider = screen.getByRole('slider', { name: 'Physical Mic gain fader' });

    fireEvent.keyDown(slider, { key: 'ArrowUp' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', -5);

    fireEvent.keyDown(slider, { key: 'ArrowDown' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', -7);

    fireEvent.keyDown(slider, { key: 'PageUp' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', 0);

    fireEvent.keyDown(slider, { key: 'PageDown' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', -12);

    fireEvent.keyDown(slider, { key: 'Home' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', -60);

    fireEvent.keyDown(slider, { key: 'End' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', 6);

    fireEvent.keyDown(slider, { key: '0' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', 0);

    // Clamps at upper bound
    rerender(
      <FaderSlider
        id="mic"
        label="Physical Mic"
        gainDb={6}
        minDb={-60}
        maxDb={6}
        muted={false}
        onChangeGainDb={onChangeGainDb}
      />,
    );
    fireEvent.keyDown(slider, { key: 'ArrowUp' });
    expect(onChangeGainDb).toHaveBeenLastCalledWith('mic', 6);
  });

  it('offsets the visual thumb wrapper when duckOffsetDb attenuation is active', () => {
    const { container, rerender } = render(
      <FaderSlider
        id="ambience"
        label="Ambience"
        gainDb={0}
        minDb={-60}
        maxDb={6}
        muted={false}
        duckOffsetDb={0}
      />,
    );

    const thumbWrap = container.querySelector('[class*="thumbSlideWrap"]') as HTMLElement | null;
    expect(thumbWrap).toBeTruthy();
    expect(thumbWrap?.style.transform).toBe('translateY(0%)');

    rerender(
      <FaderSlider
        id="ambience"
        label="Ambience"
        gainDb={0}
        minDb={-60}
        maxDb={6}
        muted={false}
        duckOffsetDb={-10}
      />,
    );

    // 10 dB duck out of 66 dB total range = 15.1515...% downward translation
    const expectedPct = ((10 / 66) * 100);
    const match = thumbWrap?.style.transform.match(/translateY\(([\d.]+)%\)/);
    expect(match).toBeTruthy();
    expect(Number(match?.[1])).toBeCloseTo(expectedPct, 4);
  });

  it('fires onToggleMute on touch/pointer tap and click without triggering fader drag', () => {
    const onChangeGainDb = vi.fn();
    const onToggleMute = vi.fn();

    render(
      <FaderSlider
        id="sfx"
        label="SFX"
        gainDb={-4.5}
        muted={false}
        showSolo={false}
        compact
        onChangeGainDb={onChangeGainDb}
        onToggleMute={onToggleMute}
      />,
    );

    const slider = screen.getByRole('slider', { name: 'SFX gain fader' });
    const trackPointerSpy = vi.fn();
    slider.addEventListener('pointerdown', trackPointerSpy);
    const pointerCaptureSpy = vi.fn();
    slider.setPointerCapture = pointerCaptureSpy;

    const muteBtn = screen.getByRole('button', { name: 'Mute SFX' });
    fireEvent.pointerDown(muteBtn, { pointerId: 1, pointerType: 'touch' });
    fireEvent.pointerUp(muteBtn, { pointerId: 1, pointerType: 'touch' });
    fireEvent.click(muteBtn);

    expect(trackPointerSpy).not.toHaveBeenCalled();
    expect(pointerCaptureSpy).not.toHaveBeenCalled();
    expect(onChangeGainDb).not.toHaveBeenCalled();
    expect(onToggleMute).toHaveBeenCalledTimes(1);
    expect(onToggleMute).toHaveBeenCalledWith('sfx');
  });
});
