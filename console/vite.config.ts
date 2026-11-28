import { defineConfig } from 'vitest/config';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';

// FSD layers are imported by name (`shared/ui`, `widgets/app-shell`), as in StudentHub.
const src = fileURLToPath(new URL('./src/', import.meta.url));

// The admin listener the dev server proxies API calls to.
const adminUrl = process.env.JAFARI_ADMIN_URL ?? 'http://127.0.0.1:9001';

export default defineConfig({
  // Served by the admin listener under /console/ (same origin as the API).
  base: '/console/',
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: [{ find: /^(shared|entities|features|widgets|pages)\//, replacement: `${src}$1/` }],
  },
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
    rollupOptions: {
      output: {
        // Long-lived vendor chunks: they change less often than the app.
        manualChunks(id) {
          if (!id.includes('node_modules')) return undefined;
          if (/node_modules\/(react|react-dom|scheduler)\//.test(id)) return 'react';
          if (id.includes('@tanstack')) return 'tanstack';
          if (id.includes('@radix-ui') || id.includes('radix-ui')) return 'radix';
          return 'vendor';
        },
      },
    },
  },
  test: {
    environment: 'jsdom',
    setupFiles: ['./src/test/setup.ts'],
    css: false,
    restoreMocks: true,
    // Whole-app tests (router, dialogs, selects) run several seconds on a
    // busy machine (CI, parallel builds); 5 s made them flaky there.
    testTimeout: 20_000,
  },
});
