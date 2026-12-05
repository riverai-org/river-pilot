export function launcher(build: {
  app: string;
  repo: string;
  commit: string;
  dirty: boolean;
}): string;
export function installLauncher(app: string, path: string): void;
export function linuxLauncher(build: { bin: string; daemons: string }): string;
