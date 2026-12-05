// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { RecordPane } from '../src/RecordPane';
import { report } from '../src/report';
import { openByDefault, ThreadChanges } from '../src/ThreadChanges';
import { clearThreadDiffsForTest } from '../src/threadDiffs';
import { defaultConfig, type FileDiff, type Thread, type ThreadDiff } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn(), workflow: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn(async () => {}) }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));

const thread = (patch: Partial<Thread> = {}): Thread => ({
  id: 'fix',
  title: 'Fix',
  cwd: '/repo',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  ...patch,
});

const file = (path: string, patch: Partial<FileDiff> = {}): FileDiff => ({
  path,
  status: 'modified',
  added: 0,
  removed: 0,
  content: 'text',
  hunks: [],
  ...patch,
});

const edited = file('src/format.js', {
  added: 2,
  removed: 1,
  hunks: [
    {
      oldStart: 7,
      oldLines: 3,
      newStart: 7,
      newLines: 4,
      lines: [' keep', '-old', '+new', '+more', ' end'],
    },
  ],
});

const ready = (files: FileDiff[], name: string | null = 'main'): ThreadDiff => ({
  state: 'ready',
  base: { name, oid: 'abc' },
  files,
  truncated: false,
});

let container: HTMLElement;
let root: Root;
const read = vi.mocked(workflow);

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  Element.prototype.scrollIntoView = vi.fn();
  clearThreadDiffsForTest();
  read.mockReset();
  vi.mocked(report).mockClear();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const show = (shown: Thread, active = true) =>
  act(async () => root.render(<ThreadChanges thread={shown} active={active} />));

/** Each drawn line as old number, new number, sign and text. */
const drawn = () =>
  [...container.querySelectorAll('.changes-line')].map((line) =>
    [...line.children].map((cell) => cell.textContent),
  );

it('numbers each line on the side it belongs to', async () => {
  read.mockResolvedValue(ready([edited]));
  await show(thread());
  expect(read).toHaveBeenCalledWith('fix', 'thread_diff');
  expect(drawn()).toEqual([
    ['7', '7', '', 'keep'],
    ['8', '', '-', 'old'],
    ['', '8', '+', 'new'],
    ['', '9', '+', 'more'],
    ['9', '10', '', 'end'],
  ]);
});

it('reads again when the turn ends while a read is under way, and shows the later diff', async () => {
  let early!: (diff: ThreadDiff) => void;
  read
    .mockImplementationOnce(() => new Promise((resolve) => (early = resolve)) as never)
    .mockResolvedValueOnce(ready([edited]));
  await show(thread({ status: 'running' }));
  expect(read).toHaveBeenCalledTimes(1);
  // The turn ends before the first read answers: that read may miss its last edits.
  await show(thread({ status: 'idle' }));
  expect(read).toHaveBeenCalledTimes(1);
  await act(async () => early(ready([])));
  expect(read).toHaveBeenCalledTimes(2);
  expect(drawn()).toHaveLength(5);
});

it('draws no text for a file marked binary or too large', async () => {
  read.mockResolvedValue(
    ready([
      file('a.png', { content: 'binary' }),
      file('b.json', { content: 'too_large', added: 90000 }),
    ]),
  );
  await show(thread());
  expect(container.querySelectorAll('.changes-file')).toHaveLength(2);
  expect(container.querySelectorAll('.changes-note')).toHaveLength(2);
  expect(drawn()).toEqual([]);
});

it('shows a state, not a diff, when the owner cannot be asked or nothing changed', async () => {
  read.mockResolvedValue({ state: 'unavailable', reason: 'owner_offline' });
  await show(thread());
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  expect(container.querySelector('.changes')).toBeNull();
  expect(report).not.toHaveBeenCalled();

  read.mockResolvedValue(ready([]));
  await show(thread({ status: 'running' }));
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  expect(container.querySelector('.changes')).toBeNull();
});

it('reads only while the tab shows, and again when the thread settles', async () => {
  read.mockResolvedValue(ready([edited]));
  await show(thread({ status: 'running' }), false);
  expect(read).not.toHaveBeenCalled();
  await show(thread({ status: 'running' }));
  expect(read).toHaveBeenCalledTimes(1);
  await show(thread({ status: 'running', title: 'Renamed' }));
  expect(read).toHaveBeenCalledTimes(1);
  await show(thread({ status: 'idle' }));
  expect(read).toHaveBeenCalledTimes(2);
});

it('keeps the last diff on screen when a later read fails, and reports the failure', async () => {
  read.mockResolvedValue(ready([edited]));
  await show(thread({ status: 'running' }));
  const failure = new Error('git failed');
  read.mockRejectedValue(failure);
  await show(thread({ status: 'idle' }));
  expect(drawn()).toHaveLength(5);
  expect(report).toHaveBeenCalledWith(failure);
  expect(container.textContent).not.toContain('git failed');
});

it('a file that starts closed opens from the file list, and its header closes it', async () => {
  const long = (path: string) =>
    file(path, {
      hunks: [
        {
          oldStart: 1,
          oldLines: 0,
          newStart: 1,
          newLines: 1600,
          lines: Array.from({ length: 1600 }, () => '+x'),
        },
      ],
    });
  const files = [long('a.txt'), edited];
  expect([...openByDefault(files)]).toEqual(['a.txt']);
  read.mockResolvedValue(ready(files));
  await show(thread());
  const header = () =>
    container.querySelector<HTMLButtonElement>(
      '.changes-file[aria-label="src/format.js"] .changes-file-header',
    )!;
  expect(header().getAttribute('aria-expanded')).toBe('false');
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.changes-files button[title="src/format.js"]')!
      .click(),
  );
  expect(header().getAttribute('aria-expanded')).toBe('true');
  expect(drawn()).toHaveLength(1605);
  await act(async () => header().click());
  expect(header().getAttribute('aria-expanded')).toBe('false');
  expect(drawn()).toHaveLength(1600);
});

it('offers Changes only when the daemon can read a diff', async () => {
  vi.stubGlobal('localStorage', {
    getItem: () => null,
    setItem: () => {},
    removeItem: () => {},
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  read.mockResolvedValue(ready([edited]));
  const pane = (capabilities: string[]) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={capabilities}>
          <RecordPane
            save={vi.fn()}
            finish={vi.fn()}
            actionsTarget={null}
            config={defaultConfig}
            warps={[]}
            threads={[thread()]}
            thread={thread()}
            reveal={vi.fn()}
            openPalette={vi.fn()}
            fail={vi.fn()}
            select={vi.fn()}
            dates={{ from: '2026-10-20', to: '2026-10-21' }}
            setDates={vi.fn()}
          />
        </DaemonCapabilities>,
      ),
    );
  const view = async () =>
    container.querySelector<HTMLButtonElement>('.workspace-empty button[aria-label="Changes"]');
  await pane([]);
  expect(await view()).toBeNull();
  await pane(['thread_diff']);
  const changes = (await view())!;
  await act(async () => changes.click());
  expect(container.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe(
    'Changes',
  );
  expect(drawn()).toHaveLength(5);
  vi.unstubAllGlobals();
});
