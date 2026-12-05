// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { FilePicker } from '../src/FilePicker';
import { fileSearch } from '../src/fileSearch';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

/** The file search worker, answering in the same task order a real one would. */
class SearchWorker {
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror = null;
  private search = fileSearch([]);
  postMessage(data: { paths?: string[]; query?: string }) {
    if (data.paths) this.search = fileSearch(data.paths);
    const { query } = data;
    if (query !== undefined)
      queueMicrotask(() => this.onmessage?.({ data: { query, results: this.search(query) } }));
  }
  terminate() {
    this.onmessage = null;
  }
}

const report = '/srv/data/ada/study/REPORT.md';
const open = vi.fn(async () => {});
const close = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('Worker', SearchWorker);
  Element.prototype.scrollIntoView = vi.fn();
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'list_workspace_files') return ['README.md', 'src/main.ts'];
    if (command === 'classify_path') {
      const { path } = args as { path: string };
      return { path, kind: path === report ? 'file' : 'missing' };
    }
    throw new Error(`unexpected ${command}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<FilePicker cwd="/work/tidewatch" host="lab-host" close={close} open={open} />);
  });
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const input = () => document.querySelector<HTMLInputElement>('.file-picker input')!;
const options = () =>
  [...document.querySelectorAll('.file-picker [role="option"]')].map((row) => row.textContent);
const footer = () => document.querySelector('.file-picker footer')?.textContent;
const classified = () =>
  vi.mocked(invoke).mock.calls.filter(([command]) => command === 'classify_path');

async function type(text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), text);
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}
/** Long enough for typing to count as paused. */
const pause = () => act(async () => new Promise((resolve) => setTimeout(resolve, 200)));

it('offers an absolute path to a file on the host first, and opens it', async () => {
  await type(report.slice(0, -1));
  await type(report);
  expect(footer()).toBe('Searching…');
  await pause();
  // Only the path typing paused on is looked up, on the workspace's host.
  expect(classified()).toEqual([
    ['classify_path', { path: report, cwd: '/work/tidewatch', host: 'lab-host' }],
  ]);
  expect(options()[0]).toBe(report);
  await act(async () => {
    input().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
  expect(open).toHaveBeenCalledExactlyOnceWith(report);
  expect(close).toHaveBeenCalledOnce();
});

it('adds nothing for an absolute path that is not a file there', async () => {
  await type('/srv/data/ada/study/MISSING.md');
  await pause();
  expect(classified()).toHaveLength(1);
  expect(options()).toEqual([]);
  expect(footer()).toBe('No matching files');
  expect(document.querySelector('.file-picker [role="alert"]')).toBeNull();
});

it('searches the workspace for anything else, without looking a path up', async () => {
  await type('readme');
  expect(options()).toEqual(['README.md']);
  await pause();
  expect(classified()).toEqual([]);
});
