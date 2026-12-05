export function runGuarded(
  command: string,
  args: string[],
  options: {
    env: NodeJS.ProcessEnv;
    monitor: { command: string; args: string[] };
    timeout?: number;
  },
): Promise<number>;
