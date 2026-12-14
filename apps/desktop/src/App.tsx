import { useEffect } from 'react';
import { applyTheme, getStoredTheme } from '@klipdeck/shared-ui';
import { DeckStudio } from './views/DeckStudio';
import type { PreviewMode } from './types/ipc';

function readPreviewMode(): PreviewMode | null {
  const param = new URLSearchParams(window.location.search).get('preview');
  if (param === 'loading' || param === 'empty' || param === 'error' || param === 'demo') {
    return param;
  }
  return null;
}

export function App() {
  useEffect(() => {
    applyTheme(getStoredTheme());
  }, []);

  return <DeckStudio previewMode={readPreviewMode()} />;
}
