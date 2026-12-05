/** The prefix the host puts on an error opening a document that does not exist. */
export const MISSING_PREFIX = '[missing] ';

/** Whether opening a document failed because it does not exist, not because of the link or permissions. */
export function isMissingDocument(error: unknown): boolean {
  return String(error)
    .replace(/^Error: /, '')
    .startsWith(MISSING_PREFIX);
}
