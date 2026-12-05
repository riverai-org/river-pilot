// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Item, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

const reply = [
  'Where it lives:',
  '',
  '| Field | Value |',
  '| --- | --- |',
  '| Source | `repository` |',
  '| Owner | ada |',
  '| Rate | $x$ |',
].join('\n');

let container: HTMLDivElement;
let root: Root;

function thread(id: string, draft: string): Thread {
  return {
    id,
    title: 'Thread',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft,
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

async function mount() {
  const subject = thread('thread', '');
  const item: Item = {
    id: 'reply',
    threadId: subject.id,
    kind: 'assistant',
    state: 'complete',
    text: reply,
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: subject.id,
    items: [item],
    before: null,
  }));
  await act(async () =>
    root.render(
      <ThreadChat
        thread={subject}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => subject)}
        fail={vi.fn()}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    ),
  );
}

function textNode(text: string): Text {
  const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode() as Text | null;
  while (node && node.data !== text) node = walker.nextNode() as Text | null;
  if (!node) throw new Error(`No text node is ${text}`);
  return node;
}

/** Selects from the start of `from` to the end of `to`, then copies as the browser does. */
function copy(from: string, to: string | Node = from) {
  const start = textNode(from);
  const range = document.createRange();
  range.setStart(start, 0);
  if (typeof to === 'string') range.setEnd(textNode(to), textNode(to).data.length);
  else range.setEndAfter(to);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  const data = new Map<string, string>();
  const event = new Event('copy', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', {
    value: {
      setData: (type: string, value: string) => data.set(type, value),
      getData: (type: string) => data.get(type) ?? '',
    },
  });
  start.parentElement!.dispatchEvent(event);
  return { data, prevented: event.defaultPrevented };
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.getSelection()?.removeAllRanges();
  vi.unstubAllGlobals();
});

it('copies inline code selected in a table cell as clean semantic HTML and plain text, without styled boxes', async () => {
  await mount();
  const { data, prevented } = copy('repository');
  expect(prevented).toBe(true);
  expect(data.get('text/plain')).toBe('repository');
  expect(data.get('text/html')).toBe('<code>repository</code>');
  expect(data.get('text/html')).not.toMatch(/\bstyle=|\bclass=|<table/i);
});

it('copies a selection across table cells as tab-separated plain text and clean semantic table HTML', async () => {
  await mount();
  const { data } = copy('Source', 'ada');
  expect(data.get('text/plain')).toBe('Source\trepository\nOwner\tada');
  expect(data.get('text/html')).toBe(
    '<table><tbody><tr><td>Source</td><td><code>repository</code></td></tr><tr><td>Owner</td><td>ada</td></tr></tbody></table>',
  );
  expect(data.get('text/html')).not.toMatch(/\bstyle=|\bclass=/i);
});

it('copies a formula cell once, without its hidden TeX source', async () => {
  await mount();
  await act(async () => vi.dynamicImportSettled());
  const row = textNode('Rate').parentElement!.closest('tr')!;
  expect(row.querySelector('annotation')).not.toBeNull();
  const { data } = copy('Owner', row);
  expect(data.get('text/plain')).toBe('Owner\tada\nRate\tx');
  expect(data.get('text/html')).toBe(
    '<table><tbody><tr><td>Owner</td><td>ada</td></tr><tr><td>Rate</td><td>x</td></tr></tbody></table>',
  );
  expect(data.get('text/html')).not.toContain('<annotation');
});

it('copies a selection outside tables as its text', async () => {
  await mount();
  const { data } = copy('Where it lives:');
  expect(data.get('text/plain')).toBe('Where it lives:');
  expect(data.has('text/html')).toBe(false);
});
