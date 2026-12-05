import { describe, expect, it } from 'vitest';
import { isMissingDocument } from '../src/missingDocument';

describe('isMissingDocument', () => {
  it('recognizes only the host marker for a document that does not exist', () => {
    expect(isMissingDocument('[missing] opening document /w/a.md: no such file')).toBe(true);
    expect(isMissingDocument(new Error('[missing] opening document /w/a.md: no such file'))).toBe(
      true,
    );
    expect(isMissingDocument('[link] Not connected to vm')).toBe(false);
    expect(isMissingDocument('opening document /w/a.md: Permission denied')).toBe(false);
  });
});
