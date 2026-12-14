export type ThemeId = 'stage';

export const THEME_STORAGE_KEY = 'klipdeck-theme';
export const DEFAULT_THEME: ThemeId = 'stage';

export interface ThemeDefinition {
  id: ThemeId;
  label: string;
  description: string;
  themeColor: string;
}

export const THEMES: ReadonlyArray<ThemeDefinition> = [
  {
    id: 'stage',
    label: 'High-Contrast Stage',
    description: 'Arm’s-length glanceability with stronger borders and AAA contrast',
    themeColor: '#000000',
  },
];

export function isThemeId(value: unknown): value is ThemeId {
  return value === 'stage';
}

export function getStoredTheme(): ThemeId {
  if (typeof window === 'undefined') {
    return DEFAULT_THEME;
  }
  try {
    const stored = window.localStorage.getItem(THEME_STORAGE_KEY);
    return isThemeId(stored) ? stored : DEFAULT_THEME;
  } catch {
    return DEFAULT_THEME;
  }
}

export function applyTheme(theme: ThemeId = DEFAULT_THEME): ThemeId {
  const nextTheme: ThemeId = isThemeId(theme) ? theme : DEFAULT_THEME;

  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', nextTheme);

    const metaThemeColor = document.querySelector('meta[name="theme-color"]');
    if (metaThemeColor) {
      metaThemeColor.setAttribute('content', THEMES[0].themeColor);
    }
  }

  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, nextTheme);
    } catch {
      // Ignore storage failures in restricted/private webview contexts.
    }
  }

  return nextTheme;
}
