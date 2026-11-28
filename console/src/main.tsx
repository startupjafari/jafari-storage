import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './app/app';
import { applyTheme, loadTheme } from 'shared/lib/theme';
import { initLocale } from 'shared/i18n';
import './app/globals.css';

applyTheme(loadTheme());
initLocale();

const container = document.getElementById('root');
if (!container) throw new Error('missing #root');

createRoot(container).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
