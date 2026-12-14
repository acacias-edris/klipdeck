export interface ShortcutKeyFormatResult {
  shortcut: string | null;
  isModifierOnly: boolean;
  pendingPreview: string;
}

export interface ReservedShortcutCheckOptions {
  panicShortcut?: string | null;
  toggleShortcut?: string | null;
  reservedShortcuts?: ReadonlyArray<{ shortcut: string; reason: string }>;
}

const RESERVED_OS_COMBOS: ReadonlyArray<{ shortcut: string; reason: string }> = [
  { shortcut: 'Alt+Tab', reason: 'Reserved by the OS for window switching.' },
  { shortcut: 'Alt+Shift+Tab', reason: 'Reserved by the OS for window switching.' },
  { shortcut: 'Alt+F4', reason: 'Reserved by the OS for closing windows.' },
  { shortcut: 'Alt+Esc', reason: 'Reserved by the OS for window cycling.' },
  { shortcut: 'Ctrl+Alt+Delete', reason: 'Reserved by the OS security screen.' },
  { shortcut: 'Ctrl+Shift+Esc', reason: 'Reserved by the OS Task Manager.' },
  { shortcut: 'Super+L', reason: 'Reserved by the OS for screen lock.' },
  { shortcut: 'Esc', reason: 'Esc is used to cancel recording and close dialogs.' },
  { shortcut: 'Tab', reason: 'Tab is used for keyboard focus navigation.' },
  { shortcut: 'Shift+Tab', reason: 'Shift+Tab is used for reverse focus navigation.' },
];

const MODIFIER_KEYS = new Set(['Control', 'Shift', 'Alt', 'Meta', 'OS', 'Super', 'AltGraph']);

function mapCodeOrKeyToToken(code: string, key: string): string | null {
  const c = code.trim();
  const k = key.trim();

  if (/^Key([A-Z])$/.test(c)) {
    return c.slice(3);
  }
  if (/^Digit([0-9])$/.test(c)) {
    return c.slice(5);
  }
  if (/^F([1-9]|1[0-9]|2[0-4])$/i.test(c)) {
    return `F${c.slice(1)}`;
  }
  if (/^Numpad([0-9])$/.test(c)) {
    return c;
  }

  switch (c) {
    case 'NumpadAdd':
    case 'NumpadSubtract':
    case 'NumpadMultiply':
    case 'NumpadDivide':
    case 'NumpadDecimal':
    case 'NumpadEnter':
    case 'NumpadEqual':
      return c;
    case 'Escape':
      return 'Esc';
    case 'Space':
      return 'Space';
    case 'Tab':
    case 'Enter':
    case 'Backspace':
    case 'Delete':
    case 'Insert':
    case 'Home':
    case 'End':
    case 'PageUp':
    case 'PageDown':
    case 'PrintScreen':
    case 'ScrollLock':
    case 'Pause':
    case 'CapsLock':
    case 'NumLock':
      return c;
    case 'ArrowUp':
      return 'Up';
    case 'ArrowDown':
      return 'Down';
    case 'ArrowLeft':
      return 'Left';
    case 'ArrowRight':
      return 'Right';
    case 'Backquote':
    case 'Minus':
    case 'Equal':
    case 'BracketLeft':
    case 'BracketRight':
    case 'Backslash':
    case 'Semicolon':
    case 'Quote':
    case 'Comma':
    case 'Period':
    case 'Slash':
      return c;
    case 'AudioVolumeUp':
    case 'VolumeUp':
      return 'VolumeUp';
    case 'AudioVolumeDown':
    case 'VolumeDown':
      return 'VolumeDown';
    case 'AudioVolumeMute':
    case 'VolumeMute':
      return 'VolumeMute';
    case 'MediaPlayPause':
    case 'MediaStop':
    case 'MediaTrackNext':
    case 'MediaTrackPrevious':
      return c;
    default:
      break;
  }

  if (k.length === 1) {
    if (/^[a-z]$/i.test(k)) return k.toUpperCase();
    if (/^[0-9]$/.test(k)) return k;
    if (k === ' ') return 'Space';
  }
  if (/^F([1-9]|1[0-9]|2[0-4])$/i.test(k)) {
    return `F${k.slice(1)}`;
  }
  if (k === 'Escape' || k === 'Esc') return 'Esc';
  if (k === 'ArrowUp') return 'Up';
  if (k === 'ArrowDown') return 'Down';
  if (k === 'ArrowLeft') return 'Left';
  if (k === 'ArrowRight') return 'Right';
  if (
    k === 'Tab' ||
    k === 'Enter' ||
    k === 'Backspace' ||
    k === 'Delete' ||
    k === 'Insert' ||
    k === 'Home' ||
    k === 'End' ||
    k === 'PageUp' ||
    k === 'PageDown' ||
    k === 'CapsLock' ||
    k === 'ScrollLock' ||
    k === 'Pause' ||
    k === 'NumLock'
  ) {
    return k;
  }

  return null;
}

function canonicalizeSingleToken(rawToken: string): string {
  const upper = rawToken.trim().toUpperCase();
  if (/^KEY([A-Z])$/.test(upper)) return upper.slice(3);
  if (/^[A-Z]$/.test(upper)) return upper;
  if (/^DIGIT([0-9])$/.test(upper)) return upper.slice(5);
  if (/^[0-9]$/.test(upper)) return upper;
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(upper)) return upper;
  if (/^NUMPAD([0-9])$/.test(upper)) return `Numpad${upper.slice(6)}`;
  if (/^NUM([0-9])$/.test(upper)) return `Numpad${upper.slice(3)}`;

  switch (upper) {
    case 'ESC':
    case 'ESCAPE':
      return 'Esc';
    case 'SPACE':
      return 'Space';
    case 'TAB':
      return 'Tab';
    case 'ENTER':
    case 'RETURN':
      return 'Enter';
    case 'BACKSPACE':
      return 'Backspace';
    case 'DELETE':
    case 'DEL':
      return 'Delete';
    case 'INSERT':
    case 'INS':
      return 'Insert';
    case 'HOME':
      return 'Home';
    case 'END':
      return 'End';
    case 'PAGEUP':
    case 'PGUP':
      return 'PageUp';
    case 'PAGEDOWN':
    case 'PGDN':
      return 'PageDown';
    case 'PRINTSCREEN':
      return 'PrintScreen';
    case 'SCROLLLOCK':
      return 'ScrollLock';
    case 'PAUSE':
    case 'PAUSEBREAK':
      return 'Pause';
    case 'CAPSLOCK':
      return 'CapsLock';
    case 'NUMLOCK':
      return 'NumLock';
    case 'ARROWUP':
    case 'UP':
      return 'Up';
    case 'ARROWDOWN':
    case 'DOWN':
      return 'Down';
    case 'ARROWLEFT':
    case 'LEFT':
      return 'Left';
    case 'ARROWRIGHT':
    case 'RIGHT':
      return 'Right';
    case 'MOUSE4':
    case 'XBUTTON1':
      return 'Mouse4';
    case 'MOUSE5':
    case 'XBUTTON2':
      return 'Mouse5';
    default:
      return rawToken.trim();
  }
}

export function normalizeShortcutString(raw: string): string {
  const parts = raw
    .split('+')
    .map((p) => p.trim())
    .filter(Boolean);
  if (parts.length === 0) return '';

  let ctrl = false;
  let alt = false;
  let shift = false;
  let superMod = false;
  let mainKey = '';

  for (const part of parts) {
    const upper = part.toUpperCase();
    if (
      upper === 'CTRL' ||
      upper === 'CONTROL' ||
      upper === 'CMDORCTRL' ||
      upper === 'COMMANDORCONTROL'
    ) {
      ctrl = true;
    } else if (upper === 'ALT' || upper === 'OPTION') {
      alt = true;
    } else if (upper === 'SHIFT') {
      shift = true;
    } else if (
      upper === 'SUPER' ||
      upper === 'META' ||
      upper === 'CMD' ||
      upper === 'COMMAND' ||
      upper === 'WIN'
    ) {
      superMod = true;
    } else {
      mainKey = canonicalizeSingleToken(part);
    }
  }

  const out: string[] = [];
  if (ctrl) out.push('Ctrl');
  if (alt) out.push('Alt');
  if (shift) out.push('Shift');
  if (superMod) out.push('Super');
  if (mainKey) out.push(mainKey);
  return out.join('+');
}

export function shortcutsMatch(
  a: string | null | undefined,
  b: string | null | undefined,
): boolean {
  const na = a ? normalizeShortcutString(a) : '';
  const nb = b ? normalizeShortcutString(b) : '';
  if (!na || !nb) return false;
  return na.toLowerCase() === nb.toLowerCase();
}

export function formatShortcutBadge(raw: string): string {
  const normalized = normalizeShortcutString(raw);
  return (normalized || raw).toUpperCase();
}

export function formatKeyboardEventToShortcut(
  event: Pick<KeyboardEvent, 'key' | 'code' | 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey'>,
): ShortcutKeyFormatResult {
  const mods: string[] = [];
  if (event.ctrlKey) mods.push('Ctrl');
  if (event.altKey) mods.push('Alt');
  if (event.shiftKey) mods.push('Shift');
  if (event.metaKey) mods.push('Super');

  if (MODIFIER_KEYS.has(event.key)) {
    return {
      shortcut: null,
      isModifierOnly: true,
      pendingPreview: mods.length > 0 ? `${mods.join('+')} + …` : 'Press key combo…',
    };
  }

  const keyToken = mapCodeOrKeyToToken(event.code ?? '', event.key ?? '');
  if (!keyToken) {
    return {
      shortcut: null,
      isModifierOnly: false,
      pendingPreview: mods.length > 0 ? `${mods.join('+')} + …` : 'Unsupported key',
    };
  }

  const shortcut = [...mods, keyToken].join('+');
  return {
    shortcut,
    isModifierOnly: false,
    pendingPreview: shortcut,
  };
}

/**
 * Returns `true` if a shortcut is a bare A–Z or Space typing key with no modifier keys.
 */
export function isBareTypingKey(shortcut: string): boolean {
  const normalized = normalizeShortcutString(shortcut);
  if (!normalized || normalized.includes('+')) {
    return false;
  }
  return /^[A-Z]$/.test(normalized) || normalized === 'Space';
}

export function checkReservedShortcut(
  shortcut: string,
  options: ReservedShortcutCheckOptions = {},
): string | null {
  const normalized = normalizeShortcutString(shortcut);
  if (!normalized) return 'Shortcut cannot be empty.';

  for (const entry of RESERVED_OS_COMBOS) {
    if (shortcutsMatch(normalized, entry.shortcut)) {
      return entry.reason;
    }
  }

  if (shortcutsMatch(normalized, 'Ctrl+K')) {
    return 'Ctrl+K is reserved for Quick Search.';
  }

  const panicKey = options.panicShortcut ?? 'Shift+Esc';
  if (panicKey && shortcutsMatch(normalized, panicKey)) {
    return `${panicKey} is reserved for Panic Stop All.`;
  }

  if (options.toggleShortcut && shortcutsMatch(normalized, options.toggleShortcut)) {
    return `${options.toggleShortcut} is reserved for toggling Global Shortcuts.`;
  }

  if (options.reservedShortcuts) {
    for (const custom of options.reservedShortcuts) {
      if (shortcutsMatch(normalized, custom.shortcut)) {
        return custom.reason;
      }
    }
  }

  return null;
}
