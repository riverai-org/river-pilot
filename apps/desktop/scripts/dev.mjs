import { spawn } from 'node:child_process';
import { DEV_IDENTIFIER } from './cargo-app.mjs';

const vite = spawn('pnpm', ['run', 'web'], { stdio: 'inherit' });
const desktop = spawn(
  'pnpm',
  ['exec', 'tauri', 'dev', '--config', JSON.stringify({ identifier: DEV_IDENTIFIER })],
  { stdio: 'inherit' },
);
const stop = () => {
  vite.kill();
  desktop.kill();
};
process.on('SIGINT', stop);
process.on('SIGTERM', stop);
desktop.on('exit', (code) => {
  vite.kill();
  process.exit(code ?? 1);
});
