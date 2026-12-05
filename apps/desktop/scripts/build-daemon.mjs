import { buildDaemonBinaries } from './cargo-app.mjs';

const destination = process.argv[2];
if (!destination) throw new Error('Usage: node scripts/build-daemon.mjs <destination>');
buildDaemonBinaries(destination);
