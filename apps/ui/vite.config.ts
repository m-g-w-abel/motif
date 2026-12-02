import { defineConfig, loadEnv } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { hoverGatePlugin } from './hoverGate.js';

// MOTIF_ENGINE=host:port points the proxy elsewhere than 7700 (tests with their own engine).

// In a browser dev session, /ws is proxied to a headless engine
// (`cargo run -p headless`). Inside Tauri the UI connects to the embedded
// engine directly, so the proxy is unused there.
export default defineConfig(({ command, mode }) => {
  const ENGINE = loadEnv(mode, '.', 'MOTIF_').MOTIF_ENGINE ?? '127.0.0.1:7700';
  return {
  plugins: [
    hoverGatePlugin,
    svelte({
      // In development, inject component CSS from its JavaScript instead of
      // separate virtual CSS modules: webviews (notably WebKitGTK) that reuse
      // cached modules across dev-server restarts otherwise lose styles.
      // Production builds still emit a single CSS file.
      emitCss: command === 'build',
    }),
  ],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      '/ws': { target: `ws://${ENGINE}`, ws: true },
      '/art': `http://${ENGINE}`,
      '/images': `http://${ENGINE}`,
      // Redeeming a code; the page at GET /pair is the UI's own.
      '/pair': { target: `http://${ENGINE}`, bypass: (req) => (req.method === 'GET' ? req.url : undefined) },
      // Joining a jam; the page at GET /jam (a jam link) is the UI's own.
      '/jam': { target: `http://${ENGINE}`, bypass: (req) => (req.method === 'GET' ? req.url : undefined) },
    },
  },
  build: {
    target: 'es2022',
  },
};
});
