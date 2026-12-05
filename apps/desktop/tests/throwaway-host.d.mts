export const THROWAWAY_HOSTS: readonly string[];
export const TAILSCALE_CHECK: string;
export function throwawayHosts(
  root: string,
  binary: string,
): Promise<{ ssh: string; daemons: string; homes: string }>;
export function writeDaemonBuild(daemons: string, binary: string, variant?: string): Promise<void>;
export function stopThrowawayDaemons(env: Record<string, string | undefined>): void;
