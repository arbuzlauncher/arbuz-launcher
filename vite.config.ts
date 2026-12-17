import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { lazyDictionaries } from './scripts/vite-i18n.mjs';

// https://vitejs.dev/config/
export default defineConfig({
  plugins: [react(), lazyDictionaries()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**'] },
  },
  build: {
    target: 'es2021',
    minify: 'esbuild',
    sourcemap: false,
    cssMinify: true,
  },
});
