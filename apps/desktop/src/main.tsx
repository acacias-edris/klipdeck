import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { applyTheme, getStoredTheme } from '@klipdeck/shared-ui';
import '@klipdeck/shared-ui/styles/tokens.css';
import '@klipdeck/shared-ui/styles/motion.css';
import '@klipdeck/shared-ui/styles/base.css';
import { App } from './App';

applyTheme(getStoredTheme());

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
