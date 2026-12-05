import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const frontendExtension = process.env.RIVER_PILOT_FRONTEND_EXTENSION
  ? resolve(process.env.RIVER_PILOT_FRONTEND_EXTENSION)
  : fileURLToPath(new URL('./src/extensionsDefault.ts', import.meta.url));

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  envPrefix: ['VITE_'],
  resolve: {
    alias: {
      '@river-pilot-extensions': frontendExtension,
      // The browser decoder requires document, which workers do not have.
      'decode-named-character-reference': fileURLToPath(
        import.meta.resolve('decode-named-character-reference'),
      ),
    },
  },
});
