import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

export default defineConfig({
  root: 'ui',
  plugins: [svelte()],
  build: { outDir: '../ui-dist', emptyOutDir: true },
  // In the browser, `pnpm dev` sends the WebSocket to a gateway started with `cargo run -p susurro-gateway`.
  server: { port: 5173, strictPort: true, proxy: { '/ws': { target: 'ws://127.0.0.1:8080', ws: true } } },
  clearScreen: false,
});
