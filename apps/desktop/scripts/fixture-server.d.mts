export function startFixtureServer(
  command: string,
  args: string[],
  options?: { env?: NodeJS.ProcessEnv; timeout?: number },
): Promise<{ port: number; pid: number; stop(): Promise<void> }>;
