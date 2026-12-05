export type Listing = Record<string, { name: string; versions: string[] }[]>;
export type Exception = { name: string; versions?: string[]; license: string };

export const ALLOWED: Set<string>;
export const EXCEPTIONS: Exception[];
export function check(
  listing: Listing,
  policy?: { allowed?: Set<string>; exceptions?: Exception[] },
): { packages: number; problems: string[] };
