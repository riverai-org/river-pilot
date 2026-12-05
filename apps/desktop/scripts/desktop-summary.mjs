import { existsSync, readFileSync } from 'node:fs';

// A verdict the runner timed: `Desktop scenario 3/14 FAILED (exit 1) in 19.9s: tests/x.e2e.mjs`,
// alone or after `::group::` on GitHub Actions.
const TIMED = /Desktop scenario \d+\/\d+ (.+) in ([\d.]+)s: (\S.*)$/;
// A scenario that failed before it ran, such as when its display did not start.
// Its reason can run over several lines (what Xvfb printed), so this reads the
// whole log, not a line.
const UNTIMED = /Desktop scenario FAILED \(([\s\S]*?)\): (\S+)$/gm;
const TOTAL = /Desktop scenarios (passed|failed): \d+\/\d+/;

const cell = (text) => text.replaceAll('|', '\\|').replace(/\s*\n\s*/g, ' ');

/**
 * One shard's run of the desktop scenarios, in Markdown, from the runner's
 * output: its total, then each scenario's verdict, failures first. With no
 * output, the shard never started its scenarios.
 */
export function summarize(log, shard) {
  const out = [`### Shard ${shard}`, ''];
  if (log === undefined) return [...out, 'The scenarios did not start.', ''].join('\n');
  out.push(log.match(TOTAL)?.[0] ?? 'The runner reported no result.', '');
  const rows = [];
  for (const line of log.split('\n')) {
    const timed = line.match(TIMED);
    if (timed) rows.push({ spec: timed[3], verdict: timed[1], seconds: timed[2] });
  }
  for (const [, reason, spec] of log.matchAll(UNTIMED))
    rows.push({ spec, verdict: `FAILED (${reason})`, seconds: '—' });
  // The runner closes with each failed scenario; one no line above named
  // still gets its row.
  const listed = log.match(/^Desktop scenarios failed: .*\n((?: {2}\S+\n?)*)/m)?.[1] ?? '';
  for (const spec of listed
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean))
    if (!rows.some((row) => row.spec === spec))
      rows.push({ spec, verdict: 'FAILED (see the shard’s log)', seconds: '—' });
  if (rows.length === 0) return [...out, 'No scenario reported a verdict.', ''].join('\n');
  const failed = (row) => (row.verdict.startsWith('FAILED') ? 0 : 1);
  rows.sort((a, b) => failed(a) - failed(b) || a.spec.localeCompare(b.spec));
  out.push('| Scenario | Verdict | Seconds |', '| --- | --- | --- |');
  for (const row of rows)
    out.push(`| \`${cell(row.spec)}\` | ${cell(row.verdict)} | ${row.seconds} |`);
  return [...out, ''].join('\n');
}

if (process.argv[1] === import.meta.filename) {
  const [path, shard] = process.argv.slice(2);
  process.stdout.write(summarize(existsSync(path) ? readFileSync(path, 'utf8') : undefined, shard));
}
