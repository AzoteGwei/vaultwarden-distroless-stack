import React from 'react';
import { createRoot, hydrateRoot } from 'react-dom/client';
import { CacheProvider } from '@emotion/react';
import { CssBaseline, ThemeProvider } from '@mui/material';

import { App } from './App';
import { createEmotionCache, md2Theme } from './theme';

const cache = createEmotionCache();
const rootEl = document.getElementById('root');

if (rootEl) {
  const tree = (
    <React.StrictMode>
      <CacheProvider value={cache}>
        <ThemeProvider theme={md2Theme}>
          <CssBaseline />
          <App />
        </ThemeProvider>
      </CacheProvider>
    </React.StrictMode>
  );

  // Hydrate when pre-rendered HTML is present; fall back to createRoot in Vite dev mode.
  if (rootEl.hasChildNodes() && !rootEl.innerHTML.includes('<!--ssr-html-->')) {
    hydrateRoot(rootEl, tree);
  } else {
    createRoot(rootEl).render(tree);
  }
}
