import { existsSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const defaults = fileURLToPath(new URL('./src/extensionsDefault.ts', import.meta.url));
const extension = process.env.RIVER_PILOT_FRONTEND_EXTENSION;
// Workers and startup read extension metadata without importing React or stylesheets.
const palettes = extension && resolve(dirname(extension), 'palettes.tsx');

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  envPrefix: ['VITE_'],
  resolve: {
    // Extensions outside the package share the desktop's runtime and parser dependencies.
    dedupe: ['react', 'react-dom', '@tauri-apps/api'],
    alias: {
      '@river-pilot-extensions': extension ? resolve(extension) : defaults,
      '@river-pilot-palettes': palettes && existsSync(palettes) ? palettes : defaults,
      // The browser decoder requires document, which workers do not have.
      'decode-named-character-reference': fileURLToPath(
        import.meta.resolve('decode-named-character-reference'),
      ),
      'remark-parse': fileURLToPath(import.meta.resolve('remark-parse')),
      'strip-ansi': fileURLToPath(import.meta.resolve('strip-ansi')),
      unified: fileURLToPath(import.meta.resolve('unified')),
      'unist-util-visit': fileURLToPath(import.meta.resolve('unist-util-visit')),
    },
  },
});
