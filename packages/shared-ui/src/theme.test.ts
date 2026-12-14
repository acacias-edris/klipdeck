// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_THEME,
  THEME_STORAGE_KEY,
  THEMES,
  applyTheme,
  getStoredTheme,
  isThemeId,
} from './theme';

describe('theme utility', () => {
  beforeEach(() => {
    window.localStorage.clear();
    document.documentElement.removeAttribute('data-theme');
  });

  it('defaults to stage when localStorage is empty or holds any removed theme id', () => {
    expect(DEFAULT_THEME).toBe('stage');
    expect(getStoredTheme()).toBe('stage');

    for (const removed of ['obsidian', 'slate', 'frosted', 'expressive']) {
      window.localStorage.setItem(THEME_STORAGE_KEY, removed);
      expect(getStoredTheme()).toBe('stage');
      expect(isThemeId(removed)).toBe(false);
    }
  });

  it('persists and applies the stage theme to documentElement', () => {
    expect(THEMES).toHaveLength(1);
    expect(THEMES[0].id).toBe('stage');

    const applied = applyTheme('stage');
    expect(applied).toBe('stage');
    expect(document.documentElement.getAttribute('data-theme')).toBe('stage');
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe('stage');
    expect(getStoredTheme()).toBe('stage');
    expect(isThemeId('stage')).toBe(true);
  });
});
