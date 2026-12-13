import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import '@klipdeck/shared-ui/styles/tokens.css';
import '@klipdeck/shared-ui/styles/motion.css';
import '@klipdeck/shared-ui/styles/base.css';
import { App } from './App';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
