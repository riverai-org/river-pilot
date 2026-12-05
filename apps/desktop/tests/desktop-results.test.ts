import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { recordDesktopTest, requireDesktopTests } from '../scripts/desktop-results.mjs';

let root: string;
let receipt: string;
const spec = '/tests/desktop.e2e.mjs';

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), 'river-pilot-desktop-results-'));
  receipt = join(root, 'executed-tests.jsonl');
});

afterEach(() => rmSync(root, { recursive: true, force: true }));

describe('desktop executed-test receipts', () => {
  it('rejects a successful subprocess that did not execute tests', () => {
    const result = spawnSync(process.execPath, ['-e', 'process.exit(0)']);
    expect(result.status).toBe(0);
    expect(() => requireDesktopTests(receipt, spec)).toThrow('no executed-test receipt');
  });

  it.each(['', '\n'])('rejects an empty receipt left by a skipped suite (%j)', (contents) => {
    writeFileSync(receipt, contents);
    expect(() => requireDesktopTests(receipt, spec)).toThrow('executed no passing tests');
  });

  it('counts completed passing tests for the selected spec', () => {
    recordDesktopTest(receipt, spec);
    recordDesktopTest(receipt, spec);
    expect(requireDesktopTests(receipt, spec)).toBe(2);
  });

  it('does not use another spec to satisfy the execution requirement', () => {
    recordDesktopTest(receipt, '/tests/other.e2e.mjs');
    expect(() => requireDesktopTests(receipt, spec)).toThrow('receipt for another spec');
  });

  it('rejects a truncated receipt rather than counting it as a passing test', () => {
    writeFileSync(receipt, JSON.stringify(spec).slice(0, -1));
    expect(() => requireDesktopTests(receipt, spec)).toThrow();
  });
});
