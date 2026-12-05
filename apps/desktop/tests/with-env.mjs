#!/usr/bin/env node
// Runs a program with extra `NAME=value` environment entries, the way `env`
// does, for a session command that must reach an isolated daemon.
import { spawn } from 'node:child_process';

const args = process.argv.slice(2);
const env = { ...process.env };
while (args.length && /^[A-Z_][A-Z0-9_]*=/.test(args[0])) {
  const [name, ...value] = args.shift().split('=');
  env[name] = value.join('=');
}
const [program, ...rest] = args;
const child = spawn(program, rest, { env, stdio: 'inherit' });
child.on('exit', (code, signal) => process.exit(code ?? (signal ? 1 : 0)));
