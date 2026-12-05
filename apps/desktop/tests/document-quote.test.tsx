// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import type { EditorCommands } from '../src/editorCommands';
import FileEditor from '../src/FileEditor';
import { PlanPane } from '../src/PlanPane';
import { useQuoteRequests, type QuoteTarget } from '../src/QuoteSelection';
import type { Artifact, Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', () => ({ workflow: vi.fn(), act: vi.fn() }));
vi.mock('../src/markdownParser', async () => {
  const { parseMarkdownTree } = await import('../src/markdownTree');
  return {
    cachedDocumentMarkdown: () => undefined,
    parseDocumentMarkdown: async (text: string) => parseMarkdownTree(text),
  };
});
vi.mock('../src/PlanEditor', () => ({
  default: ({ initialValue }: { initialValue: string }) => (
    <div className="plan-editor-stub">{initialValue}</div>
  ),
}));

const VIEW = { left: 0, top: 0, right: 800, bottom: 600, width: 800, height: 600, x: 0, y: 0 };
const SELECTED = {
  left: 100,
  top: 50,
  right: 180,
  bottom: 66,
  width: 80,
  height: 16,
  x: 100,
  y: 50,
};

const thread = { id: 'owner', cwd: '/repo', status: 'idle' } as Thread;
const open: QuoteTarget = { threadId: 'shown', locked: false };
const plan: Artifact = {
  id: 'p1',
  threadId: 'owner',
  kind: 'plan',
  title: 'Ship the fix',
  summary: 'Fix the scheduler',
  text: '# Ship the fix\n\nMove the retry into the scheduler loop.\n',
  revision: 1,
  at: '2026-11-02T23:00:00Z',
};

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  localStorage.clear();
  // jsdom lays nothing out: the document fills the view and every selected
  // character sits on one line.
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(VIEW as DOMRect);
  Range.prototype.getBoundingClientRect = () => SELECTED as DOMRect;
  // The Markdown file's hidden source editor measures text through this.
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  document.getSelection()?.removeAllRanges();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.restoreAllMocks();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const nextFrame = () => act(() => new Promise<void>((done) => requestAnimationFrame(() => done())));

/** Selects `phrase` in the first text node holding it, as the browser would. */
async function select(phrase: string, within: ParentNode = container) {
  const walker = document.createTreeWalker(within, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode() as Text | null;
  while (node && !node.data.includes(phrase)) node = walker.nextNode() as Text | null;
  if (!node) throw new Error(`No text holds ${phrase}`);
  const start = node.data.indexOf(phrase);
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(node, start + phrase.length);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  document.dispatchEvent(new Event('selectionchange'));
  await nextFrame();
}

const quoteButton = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Quote in message"]');

/** Presses a chord on whatever has focus; whether something took it. */
async function chord(init: KeyboardEventInit) {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  await act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(event);
  });
  return event.defaultPrevented;
}

/** The message box of the chat showing `threadId`, as far as quotes go. */
function MessageBox({ threadId, quote }: { threadId: string; quote(text: string): void }) {
  useQuoteRequests(threadId, quote);
  return null;
}

function renderPlan(
  quote: (text: string) => void,
  target: QuoteTarget | undefined = open,
  viewActions: HTMLDivElement | null = null,
) {
  return act(async () =>
    root.render(
      <>
        <MessageBox threadId="shown" quote={quote} />
        <PlanPane
          thread={thread}
          plan={plan}
          view={() => {}}
          quoteTarget={target}
          openPalette={() => {}}
          saved={() => {}}
          trashed={() => {}}
          commands={createRef<EditorCommands>()}
          viewActions={viewActions}
          changed={() => {}}
        />
      </>,
    ),
  );
}

it('quotes text selected in a plan preview into the shown thread, by button and by shortcut', async () => {
  const quote = vi.fn();
  await renderPlan(quote);
  await act(async () => {});
  expect(container.querySelector('.plan-preview h1')?.textContent).toBe('Ship the fix');
  expect(quoteButton()).toBeNull();

  await select('retry into the scheduler');
  const button = quoteButton()!;
  expect(button.style.top).toBe(`${SELECTED.top - 6 - 28}px`);
  expect(button.style.left).toBe(`${SELECTED.left - 14}px`);
  await act(async () => button.click());
  expect(quote).toHaveBeenCalledExactlyOnceWith('retry into the scheduler');
  expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
  expect(quoteButton()).toBeNull();

  await select('Fix the scheduler');
  expect(await chord({ key: 'e', ctrlKey: true })).toBe(true);
  expect(quote).toHaveBeenLastCalledWith('Fix the scheduler');
});

it('offers no quote in a plan’s Editor view', async () => {
  const actions = document.createElement('div');
  document.body.append(actions);
  await renderPlan(vi.fn(), open, actions);
  await act(async () => {});
  const editor = [...actions.querySelectorAll('button')].find((b) => b.textContent === 'Editor')!;
  await act(async () => editor.click());
  await act(async () => vi.dynamicImportSettled());
  await select('retry into the scheduler');
  expect(container.querySelector('.plan-editor-stub')).not.toBeNull();
  expect(quoteButton()).toBeNull();
  expect(await chord({ key: 'e', ctrlKey: true })).toBe(false);
});

function renderFile(quote: (text: string) => void, target?: QuoteTarget) {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'watch_document')
      return { path: 'notes.md', content: '# Notes\n\nShip the fix today.\n', hash: 'h1' };
  });
  return act(async () =>
    root.render(
      <>
        <MessageBox threadId="shown" quote={quote} />
        <FileEditor
          path="notes.md"
          cwd="/repo"
          host={null}
          active
          dirtyChanged={() => {}}
          commands={createRef<EditorCommands>()}
          renamed={() => {}}
          viewActions={null}
          openDocument={() => {}}
          quoteTarget={target}
        />
      </>,
    ),
  );
}

it('quotes text selected in a Markdown file preview', async () => {
  const quote = vi.fn();
  await renderFile(quote, open);
  const preview = container.querySelector('.file-preview')!;
  expect(preview.querySelector('h1')?.textContent).toBe('Notes');
  await select('fix today', preview);
  await act(async () => quoteButton()!.click());
  expect(quote).toHaveBeenCalledExactlyOnceWith('fix today');
});

it('offers no quote in a document with no chat to quote in', async () => {
  await renderFile(vi.fn());
  const preview = container.querySelector('.file-preview')!;
  expect(preview.querySelector('h1')?.textContent).toBe('Notes');
  await select('fix today', preview);
  expect(quoteButton()).toBeNull();
  expect(await chord({ key: 'e', ctrlKey: true })).toBe(false);
});

it('offers no quote while the message box takes no edits, and keeps the selection for later', async () => {
  const quote = vi.fn();
  await renderPlan(quote, { ...open, locked: true });
  await act(async () => {});
  await select('retry into the scheduler');
  expect(quoteButton()).toBeNull();
  expect(await chord({ key: 'e', ctrlKey: true })).toBe(false);
  expect(document.getSelection()?.toString()).toBe('retry into the scheduler');
  expect(quote).not.toHaveBeenCalled();

  await renderPlan(quote, open);
  await act(async () => quoteButton()!.click());
  expect(quote).toHaveBeenCalledExactlyOnceWith('retry into the scheduler');
});
