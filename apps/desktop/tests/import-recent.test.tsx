// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { ImportDialog, ImportRecent } from '../src/ImportRecent';
import { report } from '../src/report';
import type { ImportCandidate } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report: vi.fn(async () => {}),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.mocked(workflow).mockReset();
  vi.mocked(report).mockClear();
  vi.unstubAllGlobals();
});

const session = (
  index: number,
  source: ImportCandidate['source'] = index % 2 ? 'codex' : 'claude',
): ImportCandidate => ({
  source,
  path: `/sessions/${index}.jsonl`,
  cwd: `/code/project-${index}`,
  title: `Session ${index}`,
  modified: '2026-11-24T09:00:00Z',
});

async function render(
  sessions: ImportCandidate[] | Error,
  imports = vi.fn(async (input: unknown) => ({ input })),
) {
  vi.mocked(workflow).mockImplementation(async (_id: string, operation: string, input) => {
    if (operation === 'import_candidates') {
      if (sessions instanceof Error) throw sessions;
      return sessions;
    }
    return imports(input);
  });
  await act(async () => root.render(<ImportRecent />));
  return imports;
}

const rows = () => [...container.querySelectorAll('.setup-import li')];
const button = (label: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find((each) =>
    each.textContent?.startsWith(label),
  );
const tick = (index: number) =>
  act(async () => rows()[index].querySelector<HTMLInputElement>('input')!.click());
const status = (index: number) => rows()[index].querySelector('.setup-import-where')?.textContent;

it('uses one Continue button for a fresh thread or the selected sessions', async () => {
  const start = vi.fn(async () => {});
  const finished = vi.fn();
  vi.mocked(workflow)
    .mockResolvedValueOnce([session(0), session(1)])
    .mockResolvedValue({});
  await act(async () => root.render(<ImportRecent start={start} finished={finished} />));
  const choices = container.querySelectorAll<HTMLInputElement>('input[type="radio"]');
  expect(choices).toHaveLength(2);
  expect(choices[0].checked).toBe(true);
  expect(container.querySelector('.setup-session-panel')?.hasAttribute('inert')).toBe(true);
  await act(async () => button('Continue')!.click());
  expect(start).toHaveBeenCalledOnce();
  expect(workflow).toHaveBeenCalledTimes(1);
  await act(async () => choices[1].click());
  expect(container.querySelector('.setup-session-panel')?.hasAttribute('inert')).toBe(false);
  expect(container.querySelectorAll('button.primary')).toHaveLength(1);
  await act(async () => button('Select none')!.click());
  expect(button('Continue')!.disabled).toBe(true);
  expect(container.querySelector('h3')?.textContent).toBe('0 of 2 selected');
  await tick(1);
  expect(container.querySelector('h3')?.textContent).toBe('1 of 2 selected');
  await act(async () => button('Continue')!.click());
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(workflow).toHaveBeenLastCalledWith(
    expect.any(String),
    'import',
    expect.objectContaining({ path: session(1).path }),
  );
  expect(finished).toHaveBeenCalledOnce();
  expect(start).toHaveBeenCalledOnce();
});

it('asks for recent sessions from every project, and offers Claude Code and Codex ones, marked', async () => {
  await render([session(0), session(1), session(2, 'cursor')]);
  expect(workflow).toHaveBeenCalledWith('', 'import_candidates', {});
  expect(
    rows().map((row) => row.querySelector('[role="img"]')?.getAttribute('aria-label')),
  ).toEqual(['Claude Code', 'Codex']);
  expect(status(1)).toContain('project-1');
});

it('shows nothing with no sessions, or a daemon too old to list them without a folder', async () => {
  await render([]);
  expect(container.querySelector('.setup-import')).toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  // What a daemon from before this feature answers a listing without a folder.
  await render(new Error('cwd must be a nonempty string'));
  expect(container.querySelector('.setup-import')).toBeNull();
  expect(report).not.toHaveBeenCalled();
});

it('reports a listing that fails for any other reason, and offers nothing', async () => {
  const failure = new Error('reading ~/.codex/sessions: permission denied');
  await render(failure);
  expect(container.querySelector('.setup-import')).toBeNull();
  expect(report).toHaveBeenCalledWith(failure);
});

it('imports every chosen session into the folder it ran in, and leaves out what is unticked', async () => {
  const imports = await render([session(0), session(1), session(2)]);
  expect(button('Import 3 sessions')).toBeDefined();
  await tick(1);
  await act(async () => button('Import 2 sessions')!.click());
  expect(imports.mock.calls.map(([input]) => input)).toEqual([
    {
      source: 'claude',
      path: '/sessions/0.jsonl',
      cwd: '/code/project-0',
      title: 'Session 0',
      humanCreated: true,
    },
    expect.objectContaining({ path: '/sessions/2.jsonl' }),
  ]);
  expect([status(0), status(2)]).toEqual(['Imported', 'Imported']);
  expect(rows()[0].querySelector('input')!.disabled).toBe(true);
  // The one left out can still come over, alone.
  await tick(1);
  await act(async () => button('Import 1 session')!.click());
  expect(imports).toHaveBeenCalledTimes(3);
  // The button stays where it was, done.
  expect(button('Imported')!.disabled).toBe(true);
});

it('chooses every session or none at once, and keeps its button in place with none chosen', async () => {
  await render([session(0), session(1), session(2)]);
  await act(async () => button('Select none')!.click());
  expect(rows().map((row) => row.querySelector('input')!.checked)).toEqual([false, false, false]);
  // No count, but the button is still there: nothing below it moves.
  expect(button('Import')!.textContent).toBe('Import');
  expect(button('Import')!.disabled).toBe(true);
  await tick(2);
  expect(button('Import 1 session')).toBeDefined();
  await act(async () => button('Select all')!.click());
  expect(button('Import 3 sessions')).toBeDefined();
  expect(button('Select none')).toBeDefined();
});

it('marks a session that failed and sends the error to the status bar, not the row', async () => {
  const imports = vi.fn(async (input: unknown) => {
    if ((input as { path: string }).path.endsWith('1.jsonl')) throw new Error('folder is gone');
    return { input };
  });
  await render([session(0), session(1)], imports);
  await act(async () => button('Import 2 sessions')!.click());
  expect(status(0)).toBe('Imported');
  expect(status(1)).toBe('Couldn’t import');
  expect(report).toHaveBeenCalledWith(new Error('folder is gone'));
  // Still chosen, so the button tries it again.
  expect(button('Import 1 session')).toBeDefined();
});

it('shows six at first, then all', async () => {
  await render(Array.from({ length: 8 }, (_, index) => session(index)));
  expect(rows()).toHaveLength(6);
  expect(button('Import 6 sessions')).toBeDefined();
  await act(async () => button('Show all 8')!.click());
  expect(rows()).toHaveLength(8);
  expect(button('Import 8 sessions')).toBeDefined();
});

it('says so in the Import sessions dialog when there is nothing to bring, and closes on Done', async () => {
  vi.mocked(workflow).mockResolvedValue([]);
  const close = vi.fn();
  await act(async () => root.render(<ImportDialog close={close} />));
  expect(container.querySelector('[role="dialog"]')?.getAttribute('aria-label')).toBe(
    'Import sessions',
  );
  expect(container.querySelector('[role="status"]')?.textContent).toContain(
    'No Claude Code or Codex sessions',
  );
  await act(async () => button('Done')!.click());
  expect(close).toHaveBeenCalled();
});

it('shows both tools being searched until the list arrives', async () => {
  let answer: (list: ImportCandidate[]) => void = () => {};
  vi.mocked(workflow).mockImplementation(
    () => new Promise((resolve) => (answer = resolve as typeof answer)),
  );
  await act(async () => root.render(<ImportRecent />));
  const searching = container.querySelector('[aria-label="Looking for sessions"]');
  expect(searching?.querySelectorAll('.tool-mark')).toHaveLength(2);
  await act(async () => answer([session(0)]));
  expect(container.querySelector('[aria-label="Looking for sessions"]')).toBeNull();
  expect(rows()).toHaveLength(1);
});

it('counts a run through on its button, and closes the dialog once every session came over', async () => {
  let release: () => void = () => {};
  vi.mocked(workflow).mockImplementation(async (_id: string, operation: string) => {
    if (operation === 'import_candidates') return [session(0), session(1)];
    await new Promise<void>((resolve) => (release = resolve));
    return {};
  });
  const close = vi.fn();
  vi.useFakeTimers();
  await act(async () => root.render(<ImportDialog close={close} />));
  act(() => button('Import 2 sessions')!.click());
  await act(async () => {});
  expect(button('Importing 1 of 2')).toBeDefined();
  expect(rows()[0].getAttribute('data-state')).toBe('importing');
  await act(async () => release());
  expect(button('Importing 2 of 2')).toBeDefined();
  await act(async () => release());
  expect(close).not.toHaveBeenCalled();
  await act(async () => vi.advanceTimersByTime(1000));
  expect(close).toHaveBeenCalled();
  vi.useRealTimers();
});

it('stays open after a run with a failure, to try again', async () => {
  vi.mocked(workflow).mockImplementation(async (_id: string, operation: string) => {
    if (operation === 'import_candidates') return [session(0)];
    throw new Error('folder is gone');
  });
  const close = vi.fn();
  vi.useFakeTimers();
  await act(async () => root.render(<ImportDialog close={close} />));
  await act(async () => button('Import 1 session')!.click());
  await act(async () => vi.advanceTimersByTime(1000));
  expect(close).not.toHaveBeenCalled();
  expect(status(0)).toBe('Couldn’t import');
  vi.useRealTimers();
});

it('tries a failed session again under the same thread ID, so it comes over once', async () => {
  const ids: string[] = [];
  let fail = true;
  vi.mocked(workflow).mockImplementation(async (id: string, operation: string) => {
    if (operation === 'import_candidates') return [session(0)];
    ids.push(id);
    if (fail) throw new Error('the link dropped before the answer');
    return {};
  });
  await act(async () => root.render(<ImportRecent />));
  await act(async () => button('Import 1 session')!.click());
  fail = false;
  await act(async () => button('Import 1 session')!.click());
  expect(ids).toHaveLength(2);
  expect(ids[1]).toBe(ids[0]);
});
