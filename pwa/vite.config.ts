import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { VitePWA } from 'vite-plugin-pwa';
import { viteSingleFile } from 'vite-plugin-singlefile';

const isSingleFile = process.env.BUILD_SINGLEFILE === '1';

export default defineConfig({
  base: './',
  plugins: [
    react(),
    ...(isSingleFile
      ? [viteSingleFile()]
      : [
          VitePWA({
            registerType: 'autoUpdate',
            manifest: {
              name: 'Vaultwarden Distroless Stack Configurator',
              short_name: 'VW Config',
              description:
                'Zero-backend deployment bundle generator for Vaultwarden Distroless Stack',
              theme_color: '#1565c0',
              background_color: '#f5f7fa',
              display: 'standalone',
            },
            workbox: {
              globPatterns: ['**/*.{js,css,html,svg,png,ico}'],
            },
          }),
        ]),
  ],
  build: {
    outDir: isSingleFile ? 'dist-single' : 'dist',
    emptyOutDir: true,
    sourcemap: false,
  },
  ssr: {
    noExternal: [
      '@mui/material',
      '@mui/icons-material',
      '@mui/system',
      '@mui/utils',
      '@mui/base',
      '@emotion/react',
      '@emotion/styled',
      '@emotion/cache',
      '@emotion/server',
    ],
  },
});
