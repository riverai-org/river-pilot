export interface ParsedPairingLink {
  version: '2';
  node: string;
  code: string;
  host: string;
  name: string;
  relays: string[];
  addrs: string[];
  lookup: string | undefined;
}

export interface PairFakePhoneOptions {
  name?: string;
  model?: string;
  os?: string;
  appVersion?: string;
  platform?: 'ios' | 'android' | 'other';
  binary?: string;
  args?: string[];
  approve: (info: { digits: string; link: ParsedPairingLink }) => Promise<void> | void;
}

export interface FakePhoneSession {
  device: string;
  host: { id: string; name: string };
  frames: unknown[];
  next: (
    description: string,
    predicate: (frame: unknown) => boolean,
    timeout?: number,
  ) => Promise<unknown>;
  call: (call: string, args?: Record<string, unknown>) => Promise<unknown>;
  readonly closed: { code: number; reason: string } | null;
  close: () => Promise<void>;
}

export function redactPairingLink(link: string): string;
export function readPairingLink(link: string): ParsedPairingLink;
export function pairFakePhone(
  link: string,
  options?: PairFakePhoneOptions,
): Promise<FakePhoneSession>;
