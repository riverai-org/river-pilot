import { expect, it } from 'vitest';
import type { Command } from '../src/commands';
import { buildSections, type PaletteInput, type Row } from '../src/paletteSearch';
import type { Thread } from '../src/types';

const command = (id: string, title: string, enabled = true): Command => ({
  id,
  title,
  group: 'Thread',
  shortcut: '',
  enabled,
  run: () => {},
});
const thread = (id: string, title: string, lastUsedAt: string, extra: Partial<Thread> = {}) =>
  ({ id, title, lastUsedAt, status: 'idle', placement: 'active', ...extra }) as Thread;

const commands = [
  command('new', 'New thread'),
  command('rename', 'Rename thread', false),
  command('reveal', 'Reveal folder'),
  command('search', 'Search threads'),
  command('prs', 'Open PRs'),
];
const threads = [
  thread('a', 'Explain the extrema search', '2026-01-01'),
  thread('b', 'Review the release notes', '2026-01-03'),
  thread('c', 'Port the CLI', '2026-01-02'),
  thread('gone', 'Review, deleted', '2026-01-09', { deleted: true }),
];

function sections(input: Partial<PaletteInput>) {
  return buildSections({
    query: '',
    scope: 'all',
    commands,
    suggested: [],
    threads,
    current: undefined,
    files: undefined,
    ...input,
  });
}
const titles = (rows: Row[]) =>
  rows.map((row) =>
    row.kind === 'command'
      ? row.command.title
      : row.kind === 'thread'
        ? row.thread.title
        : row.kind === 'file'
          ? row.match.path
          : row.title,
  );
const group = (input: Partial<PaletteInput>, id: string) =>
  sections(input).find((section) => section.id === id);

it('filters every group by the same text', () => {
  const found = sections({
    query: 're',
    files: { results: [{ path: 'README.md', score: 1, positions: [0, 1] }], status: '' },
  });
  expect(found.map((section) => section.id)).toEqual(['commands', 'threads', 'files', 'settings']);
  // A title that starts with the text, then a word that does, then the rest; what cannot run last.
  expect(titles(found[0].rows)).toEqual([
    'Reveal folder',
    'New thread',
    'Search threads',
    'Rename thread',
  ]);
  expect(titles(found[1].rows)).toEqual(['Review the release notes', 'Explain the extrema search']);
  expect(titles(found[3].rows)).toContain('Worktrees');
});

it('matches every word in any order, and marks where each sits', () => {
  const [row] = group({ query: 'thread new' }, 'commands')!.rows;
  expect(titles([row])).toEqual(['New thread']);
  expect(row.kind === 'command' && row.marks).toEqual([
    [4, 10],
    [0, 3],
  ]);
});

it('finds a command by the menu it is under and a setting by its page', () => {
  expect(titles(group({ query: 'thr prs' }, 'commands')!.rows)).toEqual(['Open PRs']);
  expect(titles(group({ query: 'agent perm' }, 'settings')!.rows)).toEqual(['Permissions']);
});

it('lists a suggested command once', () => {
  const found = sections({ suggested: [commands[0]] });
  expect(titles(found[0].rows)).toEqual(['New thread']);
  expect(titles(group({ suggested: [commands[0]] }, 'commands')!.rows)).not.toContain('New thread');
  expect(
    titles(group({ suggested: [commands[0]], scope: 'commands' }, 'commands')!.rows),
  ).toContain('New thread');
});

it('with no text shows recent threads other than the open one, and no files or settings', () => {
  const found = sections({
    current: 'b',
    files: { results: [{ path: 'a.js', score: 0, positions: [] }], status: '' },
  });
  expect(found.map((section) => section.id)).toEqual(['commands', 'threads']);
  expect(titles(found[1].rows)).toEqual(['Port the CLI', 'Explain the extrema search']);
});

it('one group alone shows only that group, with what its files are waiting on', () => {
  const found = sections({ scope: 'files', files: { results: [], status: 'Listing files…' } });
  expect(found).toEqual([
    { id: 'files', title: 'Files', rows: [], total: 0, status: 'Listing files…' },
  ]);
  expect(sections({ scope: 'files' })).toEqual([]);
  expect(sections({ scope: 'settings' })[0].rows.length).toBeGreaterThan(5);
});

it('draws a bounded list however many threads match, and says how many there are', () => {
  const many = Array.from({ length: 800 }, (_, index) =>
    thread(`t${index}`, `Thread ${index}`, `2026-01-01T00:${String(index % 60).padStart(2, '0')}`),
  );
  const shared = group({ threads: many, query: 'thread' }, 'threads')!;
  expect(shared.rows).toHaveLength(5);
  expect(shared.total).toBe(800);
  const alone = group({ threads: many, query: 'thread', scope: 'threads' }, 'threads')!;
  expect(alone.rows).toHaveLength(50);
  expect(alone.total).toBe(800);
});
