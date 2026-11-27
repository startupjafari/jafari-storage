import { defineConfig } from 'vitest/config';
import react from '@vitejs/plugin-react';

// The admin listener the dev server proxies API calls to.
const adminUrl = process.env.JAFARI_ADMIN_URL ?? 'http://127.0.0.1:9001';

export default defineConfig({
  // Served by the admin listener under /console/ (same origin as the API).
  base: '/console/',
  plugins: [react()],
  server: {
    proxy: {
      '/admin': { target: adminUrl, changeOrigin: true },
      '/health': { target: adminUrl, changeOrigin: true },
    },
  },
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    sourcemap: false,
    // The server's CSP forbids inline scripts; keep everything in files.
    assetsInlineLimit: 0,
  },
  test: {
    environment: 'jsdom',
    setupFiles: ['./src/test/setup.ts'],
    css: false,
    restoreMocks: true,
  },
});
