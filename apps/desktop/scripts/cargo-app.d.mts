export const DEV_IDENTIFIER: string;
export function buildDesktopApp(platform?: NodeJS.Platform): void;
export function desktopTestBinary(options: { build: boolean }): string;
export function buildDaemonBinaries(destination: string): void;
export function desktopAppPath(target?: string, platform?: NodeJS.Platform): string;
export function daemonBinaries(target?: string): string;
