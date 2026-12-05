/** The prefix the attached client puts on every error caused by the link, not the host. */
export const LINK_PREFIX = '[link] ';

/**
 * A call failed because the session with the host is down, not because the
 * host refused it. These never deserve an error banner: the status bar
 * already shows the link, and the caller retries when it returns.
 */
export class LinkError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'LinkError';
  }
}

export function isLinkError(error: unknown): boolean {
  return error instanceof LinkError || String(error).startsWith(LINK_PREFIX);
}

/** What a daemon's refusal of a repeated call says (`link::REPLAY_UNKNOWN`). */
const REPLAY_UNKNOWN = 'may have run before the link dropped';

/** A daemon refused a repeated call because it could no longer tell whether the call had run. */
export function refusedAsRepeat(error: unknown): boolean {
  return String(error).includes(REPLAY_UNKNOWN);
}

/** Rethrows `error` as a `LinkError` when the attached client marked it as one. */
export function classifyLinkError(error: unknown): never {
  const text = String(error);
  if (text.startsWith(LINK_PREFIX)) throw new LinkError(text.slice(LINK_PREFIX.length));
  throw error;
}
