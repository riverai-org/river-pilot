import { spawnSync } from 'node:child_process';

const packages = ['-p', 'river-pilot', '-p', 'river-pilot-core', '-p', 'river-pilot-harness'];
const commands = [
  ['pnpm', ['run', 'check']],
  ['pnpm', ['test']],
  ['pnpm', ['exec', 'prettier', '--check', '.']],
  ['cargo', ['check', ...packages, '--all-features', '--all-targets']],
  ['cargo', ['clippy', ...packages, '--all-features', '--all-targets', '--', '-D', 'warnings']],
  ['cargo', ['fmt', ...packages, '--check']],
  ['cargo', ['sort', '--check', 'core', 'harness', 'src-tauri']],
  ['cargo', ['test', ...packages, '--all-features']],
];
for (const [command, args] of commands) {
  const result = spawnSync(command, args, { stdio: 'inherit' });
  if (result.status !== 0) process.exit(result.status ?? 1);
}
