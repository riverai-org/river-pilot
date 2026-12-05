export const DAEMON_TEST_VARIABLES: Readonly<Record<string, string>>;
export const HARNESS_INPUTS: ReadonlySet<string>;
export function scenarioEnvironment(
  inherited: Record<string, string | undefined>,
): Record<string, string | undefined>;
