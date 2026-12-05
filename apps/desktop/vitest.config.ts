import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

// Node 25 and later put a Web Storage of their own on the global object,
// which shadows jsdom's `localStorage` in a test with one that has no file
// to keep it in, and no methods. The workers run without it wherever Node
// knows the flag that turns it off: Node 22 does too, where it is off anyway.
const execArgv = process.allowedNodeEnvironmentFlags.has('--no-experimental-webstorage')
  ? ['--no-experimental-webstorage']
  : [];

export default defineConfig({
  resolve: {
    preserveSymlinks: true,
    alias: {
      '@river-pilot-extensions': fileURLToPath(
        new URL('./src/extensionsDefault.ts', import.meta.url),
      ),
    },
  },
  test: {
    include: ['tests/**/*.test.{ts,tsx}'],
    setupFiles: ['tests/window-width.setup.ts', 'tests/web-locks.setup.ts'],
    execArgv,
  },
});
