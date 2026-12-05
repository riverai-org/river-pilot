import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { expect, it } from 'vitest';
import { summarize } from '../scripts/desktop-summary.mjs';

// The runner's output on GitHub Actions: each timed verdict heads a group of
// the scenario's transcript, and a scenario that failed before it ran gets an
// untimed line of its own.
const actions = [
  'Desktop scenarios (portable): 4 in shard 2/8 (3 up to 1 at a time, then 1 alone). Results: /r',
  '::group::Desktop scenario 1/4 passed (3 tests) in 16.8s: tests/split-view.e2e.mjs',
  'transcript',
  '::endgroup::',
  '::group::Desktop scenario 2/4 FAILED (exit 1) in 19.9s: tests/plan-lifecycle.e2e.mjs',
  'AssertionError: | a pipe in the transcript',
  '::endgroup::',
  'Desktop scenario FAILED (Xvfb exited (42) before naming its display: no | screens): tests/analytics.e2e.mjs',
  '::group::Desktop scenario 4/4 passed (1 tests) in 10.9s: tests/about.e2e.mjs',
  '::endgroup::',
  'Desktop scenarios failed: 2/4. Results: /r',
  '  tests/plan-lifecycle.e2e.mjs',
  '  tests/analytics.e2e.mjs',
].join('\n');

it('lists every verdict, failures first, those that failed before running included', () => {
  expect(summarize(actions, '2/8')).toBe(
    [
      '### Shard 2/8',
      '',
      'Desktop scenarios failed: 2/4',
      '',
      '| Scenario | Verdict | Seconds |',
      '| --- | --- | --- |',
      '| `tests/analytics.e2e.mjs` | FAILED (Xvfb exited (42) before naming its display: no \\| screens) | — |',
      '| `tests/plan-lifecycle.e2e.mjs` | FAILED (exit 1) | 19.9 |',
      '| `tests/about.e2e.mjs` | passed (1 tests) | 10.9 |',
      '| `tests/split-view.e2e.mjs` | passed (3 tests) | 16.8 |',
      '',
    ].join('\n'),
  );
});

it('keeps a reason that runs over several lines, and every scenario the runner lists as failed', () => {
  const log = [
    'Desktop scenario FAILED (Xvfb exited (1) before naming its display: (EE)',
    'Fatal server error:',
    '(EE) Invalid screen configuration 1280x1024x7): tests/analytics.e2e.mjs',
    'Desktop scenarios failed: 2/2. Results: /r',
    '  tests/analytics.e2e.mjs',
    '  tests/about.e2e.mjs',
    '',
  ].join('\n');

  expect(summarize(log, '1/8')).toBe(
    [
      '### Shard 1/8',
      '',
      'Desktop scenarios failed: 2/2',
      '',
      '| Scenario | Verdict | Seconds |',
      '| --- | --- | --- |',
      '| `tests/about.e2e.mjs` | FAILED (see the shard’s log) | — |',
      '| `tests/analytics.e2e.mjs` | FAILED (Xvfb exited (1) before naming its display: (EE) Fatal server error: (EE) Invalid screen configuration 1280x1024x7) | — |',
      '',
    ].join('\n'),
  );
});

it('says so when no scenario reported a verdict, or the scenarios never started', () => {
  expect(summarize('Desktop scenarios failed: 1/1. Results: /r\n', '1/8')).toBe(
    '### Shard 1/8\n\nDesktop scenarios failed: 1/1\n\nNo scenario reported a verdict.\n',
  );
  expect(summarize('', '1/8')).toBe(
    '### Shard 1/8\n\nThe runner reported no result.\n\nNo scenario reported a verdict.\n',
  );
  expect(summarize(undefined, '3/8')).toBe('### Shard 3/8\n\nThe scenarios did not start.\n');
});

it('reads the log the workflow names, and succeeds when there is none', () => {
  const dir = mkdtempSync(join(tmpdir(), 'river-pilot-summary-'));
  try {
    const log = join(dir, 'scenarios.log');
    writeFileSync(log, actions);
    const script = resolve('scripts/desktop-summary.mjs');
    expect(execFileSync(process.execPath, [script, log, '2/8'], { encoding: 'utf8' })).toBe(
      summarize(actions, '2/8'),
    );
    expect(
      execFileSync(process.execPath, [script, join(dir, 'missing.log'), '5/8'], {
        encoding: 'utf8',
      }),
    ).toBe('### Shard 5/8\n\nThe scenarios did not start.\n');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
