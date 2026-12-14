// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  formatKeyboardEventToShortcut,
  isBareTypingKey,
  normalizeShortcutString,
  shortcutsMatch,
} from '../../utils/hotkeyUtils';
import { HotkeyRecorder } from '../HotkeyRecorder';

describe('hotkeyUtils', () => {
  it('formats and normalizes modifier combinations cleanly', () => {
    expect(
      formatKeyboardEventToShortcut({
        key: '1',
        code: 'Digit1',
        ctrlKey: true,
        altKey: true,
        shiftKey: false,
        metaKey: false,
      }),
    ).toEqual({
      shortcut: 'Ctrl+Alt+1',
      isModifierOnly: false,
      pendingPreview: 'Ctrl+Alt+1',
    });

    expect(
      formatKeyboardEventToShortcut({
        key: 'Shift',
        code: 'ShiftLeft',
        ctrlKey: true,
        altKey: false,
        shiftKey: true,
        metaKey: false,
      }),
    ).toEqual({
      shortcut: null,
      isModifierOnly: true,
      pendingPreview: 'Ctrl+Shift + …',
    });

    expect(normalizeShortcutString('control + shift + keyh')).toBe('Ctrl+Shift+H');
    expect(shortcutsMatch('Shift+Escape', 'shift+esc')).toBe(true);
    expect(isBareTypingKey('K')).toBe(true);
    expect(isBareTypingKey('Space')).toBe(true);
    expect(isBareTypingKey('Ctrl+K')).toBe(false);
    expect(isBareTypingKey('F8')).toBe(false);
  });
});

describe('HotkeyRecorder', () => {
  afterEach(() => {
    cleanup();
  });

  it('captures combos, toggles recording mode, cancels with Esc, and clears with Backspace', () => {
    const onChange = vi.fn();
    const onRecordingChange = vi.fn();

    render(
      <HotkeyRecorder
        value="F7"
        label="Pad Shortcut"
        onChange={onChange}
        onRecordingChange={onRecordingChange}
      />,
    );

    const recordBtn = screen.getByRole('button', { name: /Pad Shortcut: F7/i });
    fireEvent.click(recordBtn);
    expect(onRecordingChange).toHaveBeenCalledWith(true);

    // Esc cancels recording without modifying bound value.
    fireEvent.keyDown(recordBtn, { key: 'Escape', code: 'Escape' });
    expect(onRecordingChange).toHaveBeenLastCalledWith(false);
    expect(onChange).not.toHaveBeenCalled();

    // Start recording again and capture Ctrl+Alt+1.
    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, {
      key: '1',
      code: 'Digit1',
      ctrlKey: true,
      altKey: true,
    });
    expect(onChange).toHaveBeenLastCalledWith('Ctrl+Alt+1');
    expect(onRecordingChange).toHaveBeenLastCalledWith(false);

    // Clear with Backspace while recording.
    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, { key: 'Backspace', code: 'Backspace' });
    expect(onChange).toHaveBeenLastCalledWith(null);
    expect(onRecordingChange).toHaveBeenLastCalledWith(false);
  });

  it('warns before binding bare A–Z or Space typing keys without modifiers', () => {
    const onChange = vi.fn();
    const onRecordingChange = vi.fn();

    render(
      <HotkeyRecorder
        value={null}
        label="Pad Shortcut"
        onChange={onChange}
        onRecordingChange={onRecordingChange}
      />,
    );

    const recordBtn = screen.getByRole('button', { name: /Pad Shortcut: Unbound/i });
    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, { key: 'k', code: 'KeyK' });

    // Not immediately committed; inline warning shown.
    expect(onChange).not.toHaveBeenCalled();
    expect(onRecordingChange).toHaveBeenLastCalledWith(false);
    const alert = screen.getByRole('alert');
    expect(alert.textContent).toMatch(/without Ctrl, Alt, or Shift/i);

    // Clicking Cancel dismisses warning without committing.
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onChange).not.toHaveBeenCalled();

    // Space also warns and commits only after explicit confirmation.
    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, { key: ' ', code: 'Space' });
    expect(onChange).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: /Use SPACE Anyway/i }));
    expect(onChange).toHaveBeenCalledWith('Space');
  });

  it('blocks reserved app and OS combinations', () => {
    const onChange = vi.fn();
    render(
      <HotkeyRecorder
        value={null}
        label="Pad Shortcut"
        toggleShortcut="Ctrl+Shift+H"
        panicShortcut="Shift+Esc"
        onChange={onChange}
      />,
    );

    const recordBtn = screen.getByRole('button', { name: /Pad Shortcut: Unbound/i });

    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, { key: 'k', code: 'KeyK', ctrlKey: true });
    expect(screen.getByRole('alert').textContent).toMatch(/Quick Search/i);
    expect(onChange).not.toHaveBeenCalled();

    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, { key: 'H', code: 'KeyH', ctrlKey: true, shiftKey: true });
    expect(screen.getByRole('alert').textContent).toMatch(/Toggle Global Shortcuts|toggling Global Shortcuts/i);
    expect(onChange).not.toHaveBeenCalled();
  });

  it('allows bare keys and Mouse4/5 side buttons directly in PTT mode', () => {
    const onChange = vi.fn();
    render(<HotkeyRecorder value={null} variant="ptt" label="PTT Key" onChange={onChange} />);

    const recordBtn = screen.getByRole('button', { name: /PTT Key: Unbound/i });
    fireEvent.click(recordBtn);
    fireEvent.keyDown(recordBtn, { key: 'v', code: 'KeyV' });
    expect(onChange).toHaveBeenLastCalledWith('V');

    fireEvent.click(recordBtn);
    fireEvent.mouseDown(recordBtn, { button: 3 });
    expect(onChange).toHaveBeenLastCalledWith('Mouse4');
  });
});
