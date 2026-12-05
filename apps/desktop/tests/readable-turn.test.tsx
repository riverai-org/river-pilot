// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { ToolFiles } from '../src/hooks';
import { EditGroup, RunBlock, ToolLine, workCounts } from '../src/Trace';
import { Transcript } from '../src/ThreadChat';
import { turnConclusions } from '../src/transcriptView';
import { groupWork, threadTotals, workDone, WorkContent, type WorkRun } from '../src/WorkBlock';
import type { Item } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const at = (seconds: number) => new Date(seconds * 1000).toISOString();
const item = (id: string, kind: Item['kind'], patch: Partial<Item> = {}): Item => ({
  id,
  kind,
  threadId: 'thread',
  state: 'complete',
  text: '',
  ...patch,
});
const tool = (id: string, name: string, args: unknown, patch: Partial<Item> = {}) =>
  item(id, 'tool', { tool: { name, arguments: args, output: 'done' }, ...patch });
const exited = (command: string, exitCode?: number) =>
  item(command, 'tool', { tool: { name: 'bash', arguments: { command }, output: '', exitCode } });
const run = (items: Item[]): WorkRun => ({
  kind: 'work',
  id: items[0].id,
  items,
  continuing: false,
  compactionsBefore: 0,
});
const edit = (id: string, path: string) =>
  tool(id, 'edit_file', {
    path,
    old_string: 'const a = 1;\n',
    new_string: 'let a = 1;\na += 1;\n',
  });

describe('work summary', () => {
  it('counts distinct edited files and shell commands, whatever else the run did', () => {
    const items = [
      item('thought', 'reasoning'),
      tool('read', 'read_file', { path: 'src/a.ts' }),
      edit('one', 'src/a.ts'),
      edit('again', 'src/a.ts'),
      tool('multi', 'edit_file', { edits: [{ path: 'src/b.ts' }, { path: 'src/a.ts' }] }),
      tool('new', 'write_file', { path: 'src/c.ts', content: 'x' }),
      tool('test', 'bash', { command: 'npm test' }),
      tool('legacy', 'shell', { command: ['ls'] }),
    ];
    expect(workCounts(items)).toEqual({ files: 3, commands: 2, failed: 0 });
  });

  it('says one file and one command in the singular and leaves out what did not happen', () => {
    const command = tool('test', 'bash', { command: 'npm test' });
    expect(workDone([edit('one', 'a.ts'), command])).toBe('edited 1 file · ran 1 command');
    expect(workDone([command, tool('again', 'bash', { command: 'ls' })])).toBe('ran 2 commands');
    expect(workDone([edit('one', 'a.ts'), edit('two', 'b.ts')])).toBe('edited 2 files');
    expect(workDone([item('thought', 'reasoning')])).toBe('');
  });

  it('counts the commands that exited non-zero, and none when the exit is zero or unknown', () => {
    expect(workDone([exited('npm test', 1), exited('npm run build', 0), exited('make')])).toBe(
      'ran 3 commands · 1 failed',
    );
    expect(workDone([exited('npm run build', 0), exited('make')])).toBe('ran 2 commands');
  });

  it('does not count a read-only command that exited non-zero', () => {
    expect(workDone([exited('grep -rn extrema src', 1), exited('npm test', 0)])).toBe(
      'ran 2 commands',
    );
  });

  const span = async (items: Item[], status: 'idle' | 'running') => {
    await act(async () =>
      root.render(
        <Transcript
          items={items}
          cwd="/repo"
          threadId="thread"
          status={status}
          openDocument={vi.fn()}
          fail={vi.fn()}
          fork={undefined}
        />,
      ),
    );
    return container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  };

  it('heads finished work with what it did and renders none of its calls until opened', async () => {
    const work = [
      edit('one', 'a.ts'),
      { ...exited('npm test', 1), at: at(0), doneAt: at(37) },
      item('reply', 'assistant', { text: 'Done.', at: at(40) }),
    ];
    const block = await span(work, 'idle');
    expect(block.querySelector('summary')?.textContent).toBe(
      '2 events · Worked for 37s · edited 1 file · ran 1 command · 1 failed',
    );
    expect(block.querySelector('.work-content')).toBeNull();
  });

  it('counts nothing while any of the work runs', async () => {
    const running = { ...tool('test', 'bash', { command: 'npm test' }), state: 'running' as const };
    const block = await span([edit('one', 'a.ts'), running], 'running');
    expect(block.querySelector('summary')?.textContent).toMatch(/^2 events · Working.* · bash$/);
    // A call still running in a span above the turn's newest one.
    await span(
      [
        running,
        item('note', 'assistant', { text: 'Waiting on the tests.' }),
        tool('read', 'read_file', { path: 'a.ts' }),
      ],
      'running',
    );
    const [earlier] = container.querySelectorAll('.collapsed-updates');
    expect(earlier.querySelector('summary')?.textContent).toBe('1 event');
  });
});

describe('thread totals', () => {
  it('names files and commands, each only when there are some', () => {
    expect(threadTotals({ files: ['a'], commands: 2 })).toBe('1 file changed · 2 commands');
    expect(threadTotals({ files: ['a', 'b'], commands: 1 })).toBe('2 files changed · 1 command');
    expect(threadTotals({ files: [], commands: 3 })).toBe('3 commands');
    expect(threadTotals({ files: [], commands: 0 })).toBe('');
  });
});

describe('turn conclusions', () => {
  const user = (id: string) => item(id, 'user', { text: 'do it' });
  const reply = (id: string, patch: Partial<Item> = {}) =>
    item(id, 'assistant', { text: 'ok', ...patch });
  const entries = (items: Item[]) => groupWork(items, false);

  it('marks the last reply after a turn’s last work, not the commentary before it', () => {
    const turn = [
      user('u1'),
      reply('plan'),
      tool('t1', 'bash', { command: 'ls' }),
      reply('interim'),
      tool('t2', 'bash', { command: 'ls' }),
      reply('first'),
      reply('final'),
      user('u2'),
      reply('chat'),
    ];
    expect([...turnConclusions(entries(turn), false)]).toEqual(['final']);
  });

  it('waits for a running turn to end, and skips a turn that ends on work', () => {
    const turn = [user('u1'), tool('t1', 'bash', { command: 'ls' }), reply('so far')];
    expect(turnConclusions(entries(turn), true).size).toBe(0);
    expect([...turnConclusions(entries(turn), false)]).toEqual(['so far']);
    const unfinished = [...turn, tool('t2', 'bash', { command: 'ls' })];
    expect(turnConclusions(entries(unfinished), false).size).toBe(0);
  });

  it('does not take a background message for the conclusion', () => {
    const turn = [
      user('u1'),
      tool('t1', 'bash', { command: 'ls' }),
      reply('answer'),
      reply('note', { display: 'background' }),
    ];
    expect([...turnConclusions(entries(turn), false)]).toEqual(['answer']);
  });
});

describe('command card', () => {
  it('shows the command under a described run, and the folder the call names', async () => {
    const described = tool('a', 'bash', {
      command: 'npm   test\n',
      description: 'Run the tests',
      workdir: '/repo/packages/app/',
    });
    await act(async () => root.render(<RunBlock item={described} />));
    expect(container.querySelector('.run-title')?.textContent).toBe('Run the tests');
    expect(container.querySelector('.run-line')?.textContent).toBe('npm test');
    expect(container.querySelector('.run-folder')?.getAttribute('title')).toBe(
      '/repo/packages/app/',
    );
    await act(async () => container.querySelector<HTMLButtonElement>('.run-header')!.click());
    expect(container.querySelector('.run-line')).toBeNull();
    expect(container.querySelector('.run-command')?.textContent).toBe('npm   test\n');
  });

  it('marks a non-zero exit with its code and marks nothing for zero or unknown', async () => {
    const mark = async (command: string, exitCode?: number) => {
      await act(async () => root.render(<RunBlock item={exited(command, exitCode)} />));
      return container.querySelector('.run-exit')?.textContent;
    };
    expect(await mark('npm test', 1)).toBe('exit 1');
    expect(await mark('npm test', 0)).toBeUndefined();
    expect(await mark('npm test')).toBeUndefined();
    // A lone search that exits 1 found nothing; any other non-zero exit is a failure.
    expect(await mark('grep -rn extrema src', 1)).toBeUndefined();
    expect(await mark('rg extrema src', 2)).toBe('exit 2');
    expect(await mark('cat missing-file', 1)).toBe('exit 1');
    expect(await mark('git status && npm test', 1)).toBe('exit 1');
    expect(await mark('grep -c extrema src/a.ts; npm test', 1)).toBe('exit 1');
  });

  it('does not repeat a command that is already the title', async () => {
    await act(async () => root.render(<RunBlock item={tool('a', 'bash', { command: 'ls' })} />));
    expect(container.querySelector('.run-title')?.textContent).toBe('ls');
    expect(container.querySelector('.run-line')).toBeNull();
    expect(container.querySelector('.run-folder')).toBeNull();
  });
});

describe('edits', () => {
  it('opens with each edit’s diff in view and draws none once the group closes', async () => {
    const multi = tool('multi', 'edit_file', {
      edits: [
        { path: 'src/b.ts', old_string: 'p', new_string: 'q' },
        { path: 'src/c.ts', old_string: 'r', new_string: 's' },
      ],
    });
    await act(async () => root.render(<EditGroup items={[edit('one', 'src/a.ts'), multi]} />));
    const group = container.querySelector<HTMLDetailsElement>('.edit-group')!;
    expect(group.open).toBe(true);
    expect(container.querySelectorAll('.inline-diff')).toHaveLength(3);
    const first = container.querySelector('.inline-diff')!;
    expect([...first.querySelectorAll('.diff-line')].map((line) => line.className)).toEqual([
      'diff-line del',
      'diff-line add',
      'diff-line add',
    ]);
    expect(first.querySelector('.diff-header')?.textContent).toBe('src/a.ts+2−1');
    await act(async () => {
      group.open = false;
      group.dispatchEvent(new Event('toggle'));
    });
    expect(container.querySelector('.inline-diff')).toBeNull();
  });
});

describe('file links in tool lines', () => {
  it('opens a named file through the transcript’s opener', async () => {
    const open = vi.fn();
    vi.mocked(invoke).mockResolvedValue({ path: '/repo/src/tides.js', kind: 'file' });
    await act(async () =>
      root.render(
        <ToolFiles.Provider value={{ cwd: '/repo', open }}>
          <ToolLine item={tool('read', 'read_file', { path: 'src/tides.js' })} />
        </ToolFiles.Provider>,
      ),
    );
    const line = container.querySelector<HTMLDetailsElement>('.tool-line')!;
    const link = container.querySelector<HTMLAnchorElement>('summary a.file-reference')!;
    expect(link.textContent).toBe('tides.js');
    await act(async () => link.click());
    expect(invoke).toHaveBeenCalledExactlyOnceWith('classify_path', {
      path: 'src/tides.js',
      cwd: '/repo',
    });
    expect(open).toHaveBeenCalledExactlyOnceWith('src/tides.js');
    expect(line.open).toBe(false);
  });

  it('leaves a path as plain code where nothing can open it', async () => {
    await act(async () =>
      root.render(<ToolLine item={tool('read', 'read_file', { path: 'src/tides.js' })} />),
    );
    expect(container.querySelector('a.file-reference')).toBeNull();
    expect(container.querySelector('summary code')?.textContent).toBe('tides.js');
  });
});

describe('opened work', () => {
  const thought = (id: string, patch: Partial<Item> = {}) =>
    item(id, 'reasoning', { text: 'A summary.', ...patch });
  const ran = (id: string, patch: Partial<Item['tool']> = {}, state: Item['state'] = 'complete') =>
    item(id, 'tool', {
      state,
      tool: {
        name: 'bash',
        arguments: { command: `npm run ${id}`, description: `Run ${id}` },
        output: `${id} output`,
        ...patch,
      },
    });
  const block = (id: string) => container.querySelector(`[data-call-id="${id}"]`)!;
  const steps = [
    thought('first'),
    ran('build'),
    thought('second'),
    ran('lint', { exitCode: 1 }),
    ran('test', {}, 'running'),
    thought('latest'),
  ];

  it('shows every thought and every command preview', async () => {
    await act(async () => root.render(<WorkContent run={run(steps)} />));
    expect(container.querySelectorAll('.reasoning-trace')).toHaveLength(3);
    expect(block('build').querySelector('.run-output.preview')?.textContent).toBe('build output');
    expect(block('build').querySelector('.run-line')?.textContent).toBe('npm run build');
  });
});

describe('commands in opened work', () => {
  const command = (
    id: string,
    patch: Partial<Item['tool']> = {},
    state: Item['state'] = 'complete',
  ) =>
    item(id, 'tool', {
      state,
      tool: { name: 'bash', arguments: { command: `npm run ${id}` }, output: '', ...patch },
    });

  it('shows every command as its own card', async () => {
    const steps = [command('a'), command('b'), command('c')];
    await act(async () => root.render(<WorkContent run={run(steps)} />));
    expect(container.querySelectorAll('[data-call-id]')).toHaveLength(3);
  });
});
