// @vitest-environment jsdom
import { act, createRef, useRef } from 'react';
import { createPortal } from 'react-dom';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { EditorState } from '@codemirror/state';
import { drawSelection, EditorView } from '@codemirror/view';
import { workflow } from '../src/api';
import { ApprovalPanel } from '../src/Approval';
import { copyRichText, copyText } from '../src/clipboard';
import {
  ContentContextMenu,
  lookUpLabel,
  type ContentContextMenuHandle,
} from '../src/ContentContextMenu';
import { installContextMenuGuard } from '../src/contextMenuGuard';
import { DocumentReader } from '../src/DocumentReader';
import type { EditorCommands } from '../src/editorCommands';
import FileEditor from '../src/FileEditor';
import {
  ChatMarkdown,
  DaemonCapabilities,
  OpenThread,
  ThreadDirectory,
  ThreadTitles,
} from '../src/hooks';
import { Markdown } from '../src/Markdown';
import { parseDocumentMarkdown } from '../src/markdownParser';
import { parseMarkdownTree } from '../src/markdownTree';
import { PlanPane } from '../src/PlanPane';
import { elementClipboard } from '../src/richCopy';
import { resetPlanStoreForTest } from '../src/planStore';
import { useQuoteRequests, type QuoteTarget } from '../src/QuoteSelection';
import { deleteReaderDocument, setReaderDocument } from '../src/readerStore';
import { ThreadChanges } from '../src/ThreadChanges';
import { ThreadChat } from '../src/ThreadChat';
import { ThirdPartyLicenses } from '../src/ThirdPartyLicenses';
import { Toast } from '../src/Toast';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Artifact, type Item, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/clipboard', () => ({
  copyText: vi.fn(async () => undefined),
  copyRichText: vi.fn(async () => undefined),
  copyImage: vi.fn(async () => undefined),
}));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
  workflow: vi.fn(async () => ({ plans: [] })),
}));
vi.mock('../src/markdownParser', async () => {
  const { parseMarkdownTree } = await import('../src/markdownTree');
  return {
    cachedDocumentMarkdown: () => undefined,
    parseDocumentMarkdown: vi.fn(async (text: string) => parseMarkdownTree(text)),
  };
});
vi.mock('../src/PlanEditor', () => ({
  default: ({ initialValue }: { initialValue: string }) => (
    <div className="plan-editor-stub">{initialValue}</div>
  ),
}));

const valueSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
const fail = vi.fn();

const replyText = [
  'Check the **scheduler loop** in `src/main.rs` and [Docs](https://docs.rs/tokio).',
  '',
  '```ts',
  'export const retries = 3;',
  '```',
  '',
  '| Field | Value |',
  '| --- | --- |',
  '| Source | `repository` |',
  '| Owner | ada |',
  '| Rate | $x$ |',
].join('\n');

let container: HTMLDivElement;
let root: Root;

function makeThread(id = 'thread', overrides: Partial<Thread> = {}): Thread {
  return {
    id,
    title: 'Thread',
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
    ...overrides,
  };
}

function textNode(text: string, within: ParentNode = container): Text {
  const walker = document.createTreeWalker(within, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode() as Text | null;
  while (node && !node.data.includes(text)) node = walker.nextNode() as Text | null;
  if (!node) throw new Error(`No text node contains "${text}"`);
  return node;
}

function selectPhrase(phrase: string, within: ParentNode = container) {
  const node = textNode(phrase, within);
  const start = node.data.indexOf(phrase);
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(node, start + phrase.length);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  document.dispatchEvent(new Event('selectionchange'));
  return node.parentElement!;
}

function selectRange(start: [Node, number], end: [Node, number]) {
  const range = document.createRange();
  range.setStart(start[0], start[1]);
  range.setEnd(end[0], end[1]);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  document.dispatchEvent(new Event('selectionchange'));
  return range;
}

async function rightClick(target: EventTarget, init: MouseEventInit = {}) {
  const event = new MouseEvent('contextmenu', {
    bubbles: true,
    cancelable: true,
    button: 2,
    clientX: 120,
    clientY: 80,
    ...init,
  });
  await act(async () => {
    target.dispatchEvent(event);
  });
  return event;
}

function menuButtons(): HTMLButtonElement[] {
  return [...document.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')];
}

function menuLabels(): string[] {
  return menuButtons().map((button) =>
    [...button.childNodes]
      .filter((node) => node.nodeType === Node.TEXT_NODE)
      .map((node) => node.textContent)
      .join('')
      .trim(),
  );
}

async function dismissMenu() {
  await act(async () => {
    document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
  });
  expect(document.querySelector('[role="menu"]')).toBeNull();
}

async function mountChat(
  items: Item[] = [
    {
      id: 'reply-1',
      threadId: 'thread',
      kind: 'assistant',
      state: 'complete',
      text: replyText,
    },
  ],
  config = defaultConfig,
  threadOverrides: Partial<Thread> = {},
) {
  const subject = makeThread(threadOverrides.id ?? 'thread', threadOverrides);
  const transcripts = createTranscriptCache(async () => ({
    threadId: subject.id,
    items,
    before: null,
  }));
  await act(async () =>
    root.render(
      <OpenThread value={vi.fn()}>
        <ThreadTitles value={{ 'other-thread': 'Other thread' }}>
          <ThreadDirectory value={[]}>
            <ThreadChat
              thread={subject}
              transcripts={transcripts}
              controlItems={[]}
              queued={[]}
              detailsError=""
              save={vi.fn(async () => subject)}
              fail={fail}
              config={config}
              openPalette={vi.fn()}
            />
            <Toast />
          </ThreadDirectory>
        </ThreadTitles>
      </OpenThread>,
    ),
  );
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
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  Range.prototype.getBoundingClientRect = () => new DOMRect(100, 50, 80, 16);
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  document.execCommand = ((command: string, _ui?: boolean, text?: string) => {
    if (command !== 'insertText') return false;
    const input = document.activeElement as HTMLTextAreaElement | null;
    if (!input) return false;
    const start = input.selectionStart;
    const end = input.selectionEnd;
    const next = input.value.slice(0, start) + (text ?? '') + input.value.slice(end);
    valueSetter.call(input, next);
    input.setSelectionRange(start + (text ?? '').length, start + (text ?? '').length);
    input.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  }) as typeof document.execCommand;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.body.replaceChildren();
  document.getSelection()?.removeAllRanges();
  deleteReaderDocument('thread', 'reader-item-1');
  resetPlanStoreForTest();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('shows Copy (with rich HTML + plain text), Quote in message, separator, and Copy message when right-clicking selected text in chat', async () => {
  await mountChat();
  const target = selectPhrase('scheduler loop');
  const event = await rightClick(target);
  expect(event.defaultPrevented).toBe(true);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
  expect(document.querySelector('[role="menu"] hr')).not.toBeNull();
  expect(menuButtons()[0].querySelector('kbd')?.textContent).toBeTruthy();
  expect(menuButtons()[1].querySelector('kbd')?.textContent).toBeTruthy();

  await act(async () => {
    const copyBtn = menuButtons()[0];
    copyBtn.click();
    // Simulate WebKitGTK focusing the clicked menuitem before React commits unmount,
    // which collapses document selection unless ActionMenu restores post-action ranges.
    copyBtn.focus();
    document.getSelection()?.removeAllRanges();
  });
  expect(copyRichText).toHaveBeenCalledExactlyOnceWith(
    'scheduler loop',
    '<strong>scheduler loop</strong>',
  );
  expect(document.querySelector('[role="status"]')?.textContent).toBe('Copied');
  // Selection remains intact after Copy even when button focus collapsed it mid-click.
  expect(document.getSelection()?.toString()).toBe('scheduler loop');

  // Re-open and choose Quote in message.
  await rightClick(target);
  await act(async () => {
    menuButtons()[1].click();
  });
  const composer = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  expect(composer.value).toBe('> scheduler loop\n\n');
  expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
});

it('copies table selections as TSV plain text + clean HTML table without hidden TeX annotations', async () => {
  await mountChat();
  await act(async () => vi.dynamicImportSettled());
  const start = textNode('Owner');
  const rateRow = textNode('Rate').parentElement!.closest('tr')!;
  expect(rateRow.querySelector('annotation')).not.toBeNull();
  selectRange(
    [start, 0],
    [rateRow.parentNode!, [...rateRow.parentNode!.childNodes].indexOf(rateRow) + 1],
  );

  await rightClick(start.parentElement!);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
  await act(async () => {
    menuButtons()[0].click();
  });
  expect(copyRichText).toHaveBeenCalledTimes(1);
  const [plain, html] = vi.mocked(copyRichText).mock.calls[0];
  expect(plain).toBe('Owner\tada\nRate\tx');
  expect(html).toContain('<table>');
  expect(html).toContain('<td>Owner</td>');
  expect(html).not.toContain('annotation');
});

it('offers Remember this on selected text only when memory is enabled on a rememberable message', async () => {
  await mountChat(
    [
      {
        id: 'reply-1',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: 'Remember this scheduler invariant.',
      },
    ],
    {
      ...defaultConfig,
      memory: {
        enabled: true,
        defaults: { consume: true, capture: true },
        inference: { enabled: true },
      },
    },
  );
  const target = selectPhrase('scheduler invariant');
  await rightClick(target);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Remember this', 'Copy message']);

  await act(async () => {
    menuButtons()[2].click();
  });
  expect(document.querySelector('dialog[open]')).not.toBeNull();
});

it('shows Copy message (with rich HTML + raw Markdown) on plain unselected prose in user and assistant messages and suppresses chrome controls', async () => {
  const teardown = installContextMenuGuard(document);
  try {
    await mountChat([
      {
        id: 'user-1',
        threadId: 'thread',
        kind: 'user',
        state: 'complete',
        text: 'Fix the **context menu** bug.',
      },
      {
        id: 'reply-1',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: replyText,
      },
    ]);

    const userParagraph = container.querySelector('.message.user .markdown p')!;
    const userEvent = await rightClick(userParagraph);
    expect(userEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy message']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyRichText).toHaveBeenLastCalledWith(
      'Fix the **context menu** bug.',
      expect.stringContaining('<strong>context menu</strong>'),
    );

    const assistantParagraph = container.querySelector('.message.assistant .markdown p')!;
    const assistantEvent = await rightClick(assistantParagraph);
    expect(assistantEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy message']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyRichText).toHaveBeenLastCalledWith(
      replyText,
      expect.stringContaining('<a href="https://docs.rs/tokio">Docs</a>'),
    );

    // Chrome buttons inside messages stay suppressed with no custom menu.
    for (const chrome of [
      container.querySelector('.message.assistant .copy-message')!,
      container.querySelector('.copy-code')!,
    ]) {
      expect((await rightClick(chrome)).defaultPrevented).toBe(true);
      expect(document.querySelector('[role="menu"]')).toBeNull();
    }
  } finally {
    teardown();
  }
});

it('shows Copy code and Copy message on fenced code blocks and keeps code copies pure plain text', async () => {
  await mountChat();
  const code = container.querySelector('.markdown-code-block pre code')!;
  const event = await rightClick(code);
  expect(event.defaultPrevented).toBe(true);
  expect(menuLabels()).toEqual(['Copy code', 'Copy message']);

  await act(async () => {
    menuButtons()[0].click();
  });
  expect(copyText).toHaveBeenCalledExactlyOnceWith('export const retries = 3;\n');
  expect(copyRichText).not.toHaveBeenCalled();

  // With text selected inside the code block, Copy stays pure plain text alongside block actions.
  const selectedTarget = selectPhrase('retries', code);
  await rightClick(selectedTarget);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy code', 'Copy message']);
  await act(async () => {
    menuButtons()[0].click();
  });
  expect(copyText).toHaveBeenLastCalledWith('retries');
  expect(copyRichText).not.toHaveBeenCalled();

  // Whitespace-only selections (e.g. indentation in a code block) still offer Copy (and omit Quote)
  // even after a secondary-button pointerdown pre-context snapshot.
  await mountChat([
    {
      id: 'reply-indent',
      threadId: 'thread',
      kind: 'assistant',
      state: 'complete',
      text: '```ts\n    const indented = true;\n```',
    },
  ]);
  const indentedCode = container.querySelector('.markdown-code-block pre code')!;
  const indentTarget = selectPhrase('    ', indentedCode);
  await act(async () => {
    indentTarget.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 120, clientY: 80 }),
    );
  });
  await rightClick(indentTarget);
  expect(menuLabels()).toEqual(['Copy', 'Copy code', 'Copy message']);
  await act(async () => {
    menuButtons()[0].click();
  });
  expect(copyText).toHaveBeenLastCalledWith('    ');
  expect(copyRichText).not.toHaveBeenCalled();
});

it('resolves Copy message and Copy plan from the latest registration when content updates while the menu is open', async () => {
  const subject = makeThread();
  const transcripts = createTranscriptCache(async () => ({
    threadId: subject.id,
    items: [
      {
        id: 'stream-1',
        threadId: subject.id,
        kind: 'assistant',
        state: 'complete',
        text: '**Old version**',
      },
    ],
    before: null,
  }));
  await act(async () =>
    root.render(
      <OpenThread value={vi.fn()}>
        <ThreadTitles value={{}}>
          <ThreadDirectory value={[]}>
            <ThreadChat
              thread={subject}
              transcripts={transcripts}
              controlItems={[]}
              queued={[]}
              detailsError=""
              save={vi.fn(async () => subject)}
              fail={fail}
              config={defaultConfig}
              openPalette={vi.fn()}
            />
            <Toast />
          </ThreadDirectory>
        </ThreadTitles>
      </OpenThread>,
    ),
  );

  const para = container.querySelector('.message.assistant .markdown p')!;
  await rightClick(para);
  expect(menuLabels()).toEqual(['Copy message']);

  // Stream a newer version of the message while the menu stays open; Copy message must write matching latest plain + HTML.
  await act(async () => {
    transcripts.applyLive(subject.id, {
      id: 'stream-1',
      threadId: subject.id,
      kind: 'assistant',
      state: 'complete',
      text: '**New version**',
    });
  });
  await act(async () => {
    menuButtons()[0].click();
  });
  expect(copyRichText).toHaveBeenLastCalledWith(
    '**New version**',
    expect.stringContaining('<strong>New version</strong>'),
  );

  // Same consistency check for PlanPane: update the plan revision while the menu stays open.
  const planV1: Artifact = {
    id: 'plan-fresh',
    threadId: subject.id,
    kind: 'plan',
    title: 'Fresh plan',
    summary: 'Summary',
    text: '# Plan\n\n**Draft v1**',
    revision: 1,
    at: '2026-12-03T01:00:00Z',
  };
  const renderPlan = async (plan: Artifact) => {
    await act(async () =>
      root.render(
        <PlanPane
          thread={subject}
          plan={plan}
          view={() => {}}
          openPalette={() => {}}
          saved={() => {}}
          trashed={() => {}}
          commands={createRef<EditorCommands>()}
          viewActions={null}
          changed={() => {}}
        />,
      ),
    );
    await act(async () => {});
  };
  await renderPlan(planV1);
  await rightClick(container.querySelector('.plan-preview .markdown p')!);
  expect(menuLabels()).toEqual(['Copy plan']);

  await renderPlan({ ...planV1, text: '# Plan\n\n**Draft v2**', revision: 2 });
  await act(async () => {
    menuButtons()[0].click();
  });
  expect(copyRichText).toHaveBeenLastCalledWith(
    '# Plan\n\n**Draft v2**',
    expect.stringContaining('<strong>Draft v2</strong>'),
  );

  // While an async worker parse for v3 is still pending (DOM still holds v2 + "Updating preview…"),
  // Copy plan must fall back to markdownToRichHtml(v3) so plain text and HTML match v3 without status text.
  let resolvePending!: (tree: ReturnType<typeof parseMarkdownTree>) => void;
  const mockParse = vi.mocked(parseDocumentMarkdown);
  mockParse.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        resolvePending = resolve;
      }),
  );
  try {
    await renderPlan({ ...planV1, text: '# Plan\n\n**Draft v3**', revision: 3 });
    expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
    await rightClick(container.querySelector('.plan-preview .markdown p')!);
    expect(menuLabels()).toEqual(['Copy plan']);
    await act(async () => {
      menuButtons()[0].click();
    });
    const [pendingPlain, pendingHtml] = vi.mocked(copyRichText).mock.lastCall!;
    expect(pendingPlain).toBe('# Plan\n\n**Draft v3**');
    expect(pendingHtml).toContain('<strong>Draft v3</strong>');
    expect(pendingHtml).not.toContain('Draft v2');
    expect(pendingHtml).not.toContain('Updating preview');

    // Also when the worker rejects (DOM displays error alert + previous v3), Copy plan still writes matching v4.
    resolvePending(parseMarkdownTree('# Plan\n\n**Draft v3**'));
    await act(async () => {});
    mockParse.mockRejectedValueOnce(new Error('worker crashed'));
    await renderPlan({ ...planV1, text: '# Plan\n\n**Draft v4**', revision: 4 });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('worker crashed');
    await rightClick(container.querySelector('.plan-preview .markdown p')!);
    await act(async () => {
      menuButtons()[0].click();
    });
    const [failedPlain, failedHtml] = vi.mocked(copyRichText).mock.lastCall!;
    expect(failedPlain).toBe('# Plan\n\n**Draft v4**');
    expect(failedHtml).toContain('<strong>Draft v4</strong>');
    expect(failedHtml).not.toContain('worker crashed');
    expect(failedHtml).not.toContain('Draft v3');
  } finally {
    mockParse.mockImplementation(async (text: string) => parseMarkdownTree(text));
  }
});

it('does not run HTML-to-Markdown fallback conversion when PlanPane renders an HTML brief in editor mode', async () => {
  const parseSpy = vi.spyOn(DOMParser.prototype, 'parseFromString');
  const htmlBrief: Artifact = {
    id: 'html-brief-1',
    threadId: 'thread',
    kind: 'brief',
    title: 'HTML Brief',
    summary: 'Rich HTML brief',
    text: '<!doctype html><html><body><h1>Dashboard</h1><p>Live report.</p></body></html>',
    revision: 1,
    at: '2026-12-03T01:00:00Z',
  };
  localStorage.setItem('river-pilot-plan-draft-thread-html-brief-1-view', 'editor');
  try {
    await act(async () =>
      root.render(
        <PlanPane
          thread={makeThread()}
          plan={htmlBrief}
          view={() => {}}
          openPalette={() => {}}
          saved={() => {}}
          trashed={() => {}}
          commands={createRef<EditorCommands>()}
          viewActions={null}
          changed={() => {}}
        />,
      ),
    );
    expect(container.querySelector('.plan-editor-stub')).not.toBeNull();
    expect(parseSpy).not.toHaveBeenCalled();
  } finally {
    parseSpy.mockRestore();
  }
});

it('offers Copy command and Copy output on expanded bash tool blocks and Copy on selected output', async () => {
  const teardown = installContextMenuGuard(document);
  try {
    await mountChat([
      {
        id: 'tool-1',
        threadId: 'thread',
        kind: 'tool',
        state: 'complete',
        text: '',
        tool: {
          name: 'bash',
          arguments: JSON.stringify({ command: 'cargo test --lib', description: 'Run unit tests' }),
          output: 'test result: ok. 12 passed',
        },
      },
      {
        id: 'reply-1',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: 'All green.',
      },
    ]);

    await act(async () => {
      const details = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.run-header')!.click();
    });

    const commandPre = container.querySelector('.run-command')!;
    expect((await rightClick(commandPre)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy command']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyText).toHaveBeenLastCalledWith('cargo test --lib');

    const outputPre = container.querySelector('.run-output')!;
    expect((await rightClick(outputPre)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy output']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyText).toHaveBeenLastCalledWith('test result: ok. 12 passed');

    const selected = selectPhrase('12 passed', outputPre);
    expect((await rightClick(selected)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy output']);

    // Disclosure summary & run header stay suppressed chrome.
    for (const chrome of [
      container.querySelector('.collapsed-updates > summary')!,
      container.querySelector('.run-header')!,
    ]) {
      expect((await rightClick(chrome)).defaultPrevented).toBe(true);
      expect(document.querySelector('[role="menu"]')).toBeNull();
    }
  } finally {
    teardown();
  }
});

it('allows macOS WebKit contextual word selection on right-click, preserves existing multi-word selections, clears stray off-pointer snaps on padding, and handles code blocks consistently', async () => {
  await mountChat();
  const paragraph = container.querySelector('.message.assistant .markdown p')!;
  const code = container.querySelector('.markdown-code-block pre code')!;

  // 1. Plain word right-click with no prior selection: WebKit auto-selects the word under the
  //    pointer before contextmenu -> word stays highlighted and opens selection + block actions.
  document.getSelection()?.removeAllRanges();
  Range.prototype.getClientRects = () => [new DOMRect(100, 70, 80, 18)] as unknown as DOMRectList;
  try {
    await act(async () => {
      paragraph.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 120, clientY: 79 }),
      );
    });
    selectPhrase('scheduler', paragraph);
    const wordEvent = await rightClick(paragraph, { clientX: 120, clientY: 79 });
    expect(wordEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
    expect(document.getSelection()?.toString()).toBe('scheduler');
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith('scheduler', '<strong>scheduler</strong>');
    expect(document.getSelection()?.toString()).toBe('scheduler');

    // 2. Empty whitespace/padding right-click with no prior selection:
    //    (a) Even just 3px past the word's right edge (x=183 when word ends at x=180),
    //        fresh contextual selection uses strict 0px bounds, clears the stray highlight,
    //        and opens the block-only menu.
    document.getSelection()?.removeAllRanges();
    await act(async () => {
      paragraph.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 183, clientY: 79 }),
      );
    });
    selectPhrase('scheduler', paragraph);
    const nearPadEvent = await rightClick(paragraph, { clientX: 183, clientY: 79 });
    expect(nearPadEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy message']);
    expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
    await dismissMenu();

    //    (b) Fresh contextual whitespace-only range right under the pointer is also rejected
    //        and cleared so clicking whitespace opens the block-only menu.
    document.getSelection()?.removeAllRanges();
    await act(async () => {
      paragraph.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 120, clientY: 79 }),
      );
    });
    selectPhrase(' ', paragraph);
    const wsPadEvent = await rightClick(paragraph, { clientX: 120, clientY: 79 });
    expect(wsPadEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy message']);
    expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
    await dismissMenu();

    // 3. Existing multi-word selection (Ctrl+click on macOS): selection exists at pointerdown,
    //    browser collapses or shrinks it to one word before contextmenu -> restores full range.
    const target = selectPhrase('scheduler loop', paragraph);
    await act(async () => {
      target.dispatchEvent(
        new MouseEvent('pointerdown', {
          bubbles: true,
          button: 0,
          ctrlKey: true,
          clientX: 120,
          clientY: 79,
        }),
      );
    });
    selectPhrase('scheduler', paragraph);
    const shrunkEvent = await rightClick(target, { clientX: 120, clientY: 79 });
    expect(shrunkEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
    expect(document.getSelection()?.toString()).toBe('scheduler loop');
    await dismissMenu();

    // Also restores when the browser completely collapses the existing selection.
    await act(async () => {
      target.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 120, clientY: 79 }),
      );
    });
    document.getSelection()?.removeAllRanges();
    const collapsedEvent = await rightClick(target, { clientX: 120, clientY: 79 });
    expect(collapsedEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
    expect(document.getSelection()?.toString()).toBe('scheduler loop');
    await dismissMenu();

    // 4. Right-clicking a different word outside an existing selection where WebKit selects the
    //    newly right-clicked word switches the menu to the new word.
    selectPhrase('scheduler loop', paragraph);
    Range.prototype.getClientRects = function () {
      return this.toString() === 'Check'
        ? ([new DOMRect(10, 70, 50, 18)] as unknown as DOMRectList)
        : ([new DOMRect(100, 70, 80, 18)] as unknown as DOMRectList);
    };
    await act(async () => {
      paragraph.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 30, clientY: 79 }),
      );
    });
    selectPhrase('Check', paragraph);
    const otherWordEvent = await rightClick(paragraph, { clientX: 30, clientY: 79 });
    expect(otherWordEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
    expect(document.getSelection()?.toString()).toBe('Check');
    await dismissMenu();

    // 5. Code block word right-click: WebKit auto-selects a word inside fenced code -> keeps
    //    highlight and offers plain-text Copy + Quote above Copy code / Copy message.
    document.getSelection()?.removeAllRanges();
    Range.prototype.getClientRects = () =>
      [new DOMRect(140, 210, 55, 16)] as unknown as DOMRectList;
    await act(async () => {
      code.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 160, clientY: 218 }),
      );
    });
    selectPhrase('retries', code);
    const codeWordEvent = await rightClick(code, { clientX: 160, clientY: 218 });
    expect(codeWordEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy code', 'Copy message']);
    expect(document.getSelection()?.toString()).toBe('retries');
    vi.mocked(copyRichText).mockClear();
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('retries');
    expect(copyRichText).not.toHaveBeenCalled();
  } finally {
    Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
    await act(async () => {
      window.dispatchEvent(new MouseEvent('mouseup', { button: 2 }));
    });
  }
});

it('shows macOS-only Look Up action for non-whitespace selections with clean truncation and invokes look_up_text at selection baseline', async () => {
  expect(lookUpLabel('   \n\t  ')).toBeUndefined();
  expect(lookUpLabel('  scheduler\n\tretry   loop  ')).toBe('Look Up “scheduler retry loop”');
  expect(lookUpLabel('abcdefghijklmnopqrstuvwxyz12345')).toBe(
    'Look Up “abcdefghijklmnopqrstuvwx…”',
  );
  // Never splits surrogate pairs (emoji) when truncating.
  const emojiPhrase = `${'a'.repeat(23)}🚀tail`;
  expect(lookUpLabel(emojiPhrase)).toBe(`Look Up “${'a'.repeat(23)}🚀…”`);

  await mountChat();
  const paragraph = container.querySelector('.message.assistant .markdown p')!;
  const platformSpy = vi.spyOn(navigator, 'platform', 'get');
  Range.prototype.getClientRects = () => [new DOMRect(140, 80, 92, 18)] as unknown as DOMRectList;
  try {
    // macOS: shows Look Up “…” at top of selection actions and invokes native command with baseline origin.
    platformSpy.mockReturnValue('MacIntel');
    const target = selectPhrase('scheduler loop', paragraph);
    await rightClick(target, { clientX: 170, clientY: 88 });
    expect(menuLabels()).toEqual([
      'Look Up “scheduler loop”',
      'Copy',
      'Quote in message',
      'Copy message',
    ]);
    vi.mocked(invoke).mockClear();
    await act(async () => menuButtons()[0].click());
    expect(invoke).toHaveBeenCalledWith('look_up_text', {
      text: 'scheduler loop',
      x: 140,
      y: 98,
      viewportWidth: window.innerWidth,
      viewportHeight: window.innerHeight,
    });
    expect(document.getSelection()?.toString()).toBe('scheduler loop');

    // macOS multiline selection across paragraphs: prefers the clicked text line's rect
    // (height 26, bottom 46) rather than an enclosing multiline paragraph box (height 148, bottom 168).
    await mountChat([
      {
        id: 'reply-multi-mac',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: 'First paragraph line one.\n\nSecond paragraph line two.',
      },
    ]);
    const paras = container.querySelectorAll('.message.assistant .markdown p');
    const multiRange = document.createRange();
    multiRange.setStart(paras[0].firstChild!, 0);
    multiRange.setEnd(paras[1].firstChild!, paras[1].firstChild!.textContent!.length);
    document.getSelection()!.removeAllRanges();
    document.getSelection()!.addRange(multiRange);
    Range.prototype.getClientRects = function () {
      if (
        this.startContainer === paras[0].firstChild &&
        this.endContainer === paras[0].firstChild
      ) {
        return [new DOMRect(8, 20, 320, 26)] as unknown as DOMRectList;
      }
      if (
        this.startContainer === paras[1].firstChild &&
        this.endContainer === paras[1].firstChild
      ) {
        return [new DOMRect(8, 142, 320, 26)] as unknown as DOMRectList;
      }
      // Enclosing multi-paragraph range includes full block box before line rects.
      return [
        new DOMRect(8, 20, 600, 148),
        new DOMRect(8, 20, 320, 26),
        new DOMRect(8, 142, 320, 26),
      ] as unknown as DOMRectList;
    };
    await rightClick(paras[0], { clientX: 60, clientY: 32 });
    vi.mocked(invoke).mockClear();
    await act(async () => menuButtons()[0].click());
    expect(invoke).toHaveBeenCalledWith('look_up_text', expect.objectContaining({ x: 8, y: 46 }));
    Range.prototype.getClientRects = () => [new DOMRect(140, 80, 92, 18)] as unknown as DOMRectList;

    // macOS plain unselected right-click (no selection): Look Up is hidden.
    document.getSelection()?.removeAllRanges();
    await rightClick(paras[0], { clientX: 300, clientY: 88 });
    expect(menuLabels()).toEqual(['Copy message']);
    await dismissMenu();

    // macOS whitespace-only selection: Copy stays available, Look Up is hidden.
    await mountChat([
      {
        id: 'reply-ws-mac',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: '```ts\n    const x = 1;\n```',
      },
    ]);
    const wsCode = container.querySelector('.markdown-code-block pre code')!;
    const wsTarget = selectPhrase('    ', wsCode);
    await rightClick(wsTarget, { clientX: 150, clientY: 88 });
    expect(menuLabels()).toEqual(['Copy', 'Copy code', 'Copy message']);
    await dismissMenu();

    // Linux & Windows: Look Up is hidden even when non-whitespace text is selected.
    for (const platform of ['Linux x86_64', 'Win32']) {
      platformSpy.mockReturnValue(platform);
      const codeTarget = selectPhrase('const', wsCode);
      await rightClick(codeTarget, { clientX: 150, clientY: 88 });
      expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy code', 'Copy message']);
      await dismissMenu();
    }
  } finally {
    platformSpy.mockRestore();
    Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  }
});

it('keeps LinkContextMenu on unselected, WebKit-normalized, boundary-touching, and partially-unselected links while routing spanning selections to ContentContextMenu across all six link kinds', async () => {
  const teardown = installContextMenuGuard(document);
  const planId = '655030ad-1111-4222-8333-444455556666';
  const commitSha = 'a1b2c3d';
  const commitOid = commitSha.padEnd(40, '0');
  const prUrl = 'https://github.com/acme/app/pull/42';

  vi.mocked(workflow).mockImplementation(async (_threadId, operation) => {
    if (operation === 'plans') {
      return {
        plans: [
          {
            id: planId,
            threadId: 'thread',
            kind: 'plan',
            title: 'Rollout plan',
            summary: 'Plan summary',
            state: 'active',
            revision: 1,
            at: '2026-12-03T00:00:00Z',
          },
        ],
      };
    }
    if (operation === 'github_commits') {
      return { commits: { [commitSha]: { oid: commitOid, headline: 'Fix context menu' } } };
    }
    if (operation === 'pr_preview') {
      return {
        pr: {
          id: prUrl,
          url: prUrl,
          number: 42,
          title: 'Restore custom content context menu',
          state: 'OPEN',
          isDraft: false,
          headRefName: 'feat/ctx',
          headRefOid: commitOid,
          baseRefName: 'main',
          reviewDecision: 'APPROVED',
          checks: 'passed',
          checkDetails: [],
          mergeable: 'MERGEABLE',
          mergeStateStatus: 'CLEAN',
          mergedAt: null,
          lastCheckedAt: '2026-12-03T00:00:00Z',
        },
        note: null,
      };
    }
    return { plans: [] };
  });

  function LinksSurface() {
    const surface = useRef<HTMLDivElement>(null);
    const menu = useRef<ContentContextMenuHandle>(null);
    return (
      <DaemonCapabilities value={['pr_preview', 'github_commits']}>
        <OpenThread value={vi.fn()}>
          <ThreadTitles value={{ 'other-thread': 'Other thread' }}>
            <ThreadDirectory value={[]}>
              <ChatMarkdown value>
                <div
                  ref={surface}
                  onContextMenu={(event) => menu.current?.handleContextMenu(event)}
                >
                  <article className="message assistant">
                    <div className="markdown">
                      <Markdown
                        text={`Check \`src/main.rs\`, [Tokio docs](https://docs.rs/tokio), PR [#42](${prUrl}), commit ${commitSha}, [Rollout plan](plan:${planId}), and [@Other thread](thread:other-thread) after.`}
                        cwd="/repo"
                        threadId="thread"
                        repoUrl="https://github.com/acme/app"
                        openDocument={vi.fn()}
                      />
                    </div>
                  </article>
                </div>
                <ContentContextMenu ref={menu} scroller={surface} quote={vi.fn()} />
                <Toast />
              </ChatMarkdown>
            </ThreadDirectory>
          </ThreadTitles>
        </OpenThread>
      </DaemonCapabilities>
    );
  }

  try {
    await act(async () => root.render(<LinksSurface />));
    await vi.waitFor(async () => {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
      expect(container.querySelector('a.commit-link')).not.toBeNull();
    });

    const paragraph = container.querySelector('.message.assistant .markdown p')!;
    const fileLink = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    const webLink = container.querySelector<HTMLAnchorElement>('a.web-link')!;
    const prLink = container.querySelector<HTMLAnchorElement>('a.pr-reference')!;
    const commitLink = container.querySelector<HTMLAnchorElement>('a.commit-link')!;
    const planChip = container.querySelector<HTMLButtonElement>('button.plan-reference')!;
    const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;

    // 1. Unselected links across all six kinds open LinkContextMenu with zero duplicate menus
    //    (including non-cancelable synthetic MouseEvents).
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(document.querySelectorAll('[role="menu"]').length).toBe(1);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    await rightClick(fileLink, { cancelable: false });
    expect(document.querySelectorAll('[role="menu"]').length).toBe(1);
    expect(menuLabels()).toContain('Copy path');
    expect(menuLabels()).toContain('Open in side panel');
    await dismissMenu();

    expect((await rightClick(prLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy PR URL');
    await dismissMenu();

    expect((await rightClick(commitLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy SHA');
    await dismissMenu();

    expect((await rightClick(planChip)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy reference');
    await dismissMenu();

    expect((await rightClick(threadChip)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy reference');
    await dismissMenu();

    // 1b. macOS contextual auto-selection on unselected links: even when WebKit selects a word
    //     inside the link (or bleeds across adjacent punctuation/text outside the link) between
    //     pointerdown and contextmenu, LinkContextMenu MUST still open across all six link kinds.
    for (const [linkEl, expectedItem] of [
      [webLink, 'Copy URL'],
      [fileLink, 'Copy path'],
      [prLink, 'Copy PR URL'],
      [commitLink, 'Copy SHA'],
      [planChip, 'Copy reference'],
      [threadChip, 'Copy reference'],
    ] as const) {
      document.getSelection()?.removeAllRanges();
      await act(async () => {
        linkEl.dispatchEvent(
          new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 120, clientY: 80 }),
        );
      });
      // Simulate WebKit auto-selecting inside or bleeding 1 char past the link after pointerdown.
      const range = document.createRange();
      range.setStart(linkEl, 0);
      if (linkEl.nextSibling instanceof Text && linkEl.nextSibling.data.length > 0) {
        range.setEnd(linkEl.nextSibling, 1);
      } else {
        range.selectNodeContents(linkEl);
      }
      document.getSelection()!.removeAllRanges();
      document.getSelection()!.addRange(range);
      expect((await rightClick(linkEl, { clientX: 120, clientY: 80 })).defaultPrevented).toBe(true);
      expect(menuLabels()).toContain(expectedItem);
      expect(menuLabels()).not.toContain('Quote in message');
      await dismissMenu();
      await act(async () => {
        window.dispatchEvent(new MouseEvent('mouseup', { button: 2 }));
      });
    }

    // 1c. Conversely, a PRE-EXISTING spanning selection across a link STILL routes to
    //     ContentContextMenu and restores the full spanning selection even if WebKit shrinks
    //     it down to a single word inside the link before contextmenu fires.
    selectRange([textNode('Check ', paragraph), 0], [textNode(', PR ', paragraph), 1]);
    await act(async () => {
      webLink.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 2, clientX: 120, clientY: 80 }),
      );
    });
    selectPhrase('Tokio', webLink);
    expect((await rightClick(webLink, { clientX: 120, clientY: 80 })).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message']);
    expect(document.getSelection()?.toString()).toContain('Tokio docs');
    expect(document.getSelection()?.toString()).toContain('Check');
    await dismissMenu();
    await act(async () => {
      window.dispatchEvent(new MouseEvent('mouseup', { button: 2 }));
    });

    // 2. WebKit-normalized intra-link selections & selectNode(element) keep LinkContextMenu.
    const beforeWeb = webLink.previousSibling as Text;
    const webText = textNode('Tokio docs', webLink);
    const afterWeb = webLink.nextSibling as Text;

    selectRange([beforeWeb, beforeWeb.data.length], [webText, 'Tokio'.length]);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    selectRange([webText, 'Tokio '.length], [afterWeb, 0]);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    const wholeWeb = document.createRange();
    wholeWeb.selectNode(webLink);
    document.getSelection()!.removeAllRanges();
    document.getSelection()!.addRange(wholeWeb);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    // 3. Zero-character boundary touches keep LinkContextMenu.
    selectRange([beforeWeb, 0], [webText, 0]);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    selectRange([webText, webText.data.length], [afterWeb, afterWeb.data.length]);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    // 4. Partial spanning selection: selected portion opens ContentContextMenu;
    //    unselected remainder opens LinkContextMenu.
    selectRange([textNode('Check', paragraph), 0], [webText, 'Tokio'.length]);
    Range.prototype.getClientRects = () => [new DOMRect(100, 50, 40, 16)] as unknown as DOMRectList;
    try {
      expect((await rightClick(webLink, { clientX: 120, clientY: 58 })).defaultPrevented).toBe(
        true,
      );
      expect(menuLabels()).toEqual(['Copy', 'Quote in message']);
      await dismissMenu();

      expect((await rightClick(webLink, { clientX: 180, clientY: 58 })).defaultPrevented).toBe(
        true,
      );
      expect(menuLabels()).toContain('Copy URL');
      await dismissMenu();
    } finally {
      Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
    }

    // 5. Full spanning selection routes to ContentContextMenu across every spanned link kind,
    //    while unselected links outside the selection keep LinkContextMenu.
    selectRange([textNode('Check', paragraph), 0], [textNode('src/main.rs', fileLink), 11]);
    expect((await rightClick(fileLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message']);
    await dismissMenu();

    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    selectRange([textNode('PR ', paragraph), 0], [textNode('after.', paragraph), 6]);
    for (const spanned of [prLink, commitLink, planChip, threadChip]) {
      expect((await rightClick(spanned)).defaultPrevented).toBe(true);
      expect(menuLabels()).toEqual(['Copy', 'Quote in message']);
      await dismissMenu();
    }
  } finally {
    teardown();
  }
});

it('opens custom ContentContextMenu on plain and selected text in PlanPane, Brief preview, DocumentReader, FileEditor Markdown preview, and ThreadChanges diff viewer', async () => {
  const teardown = installContextMenuGuard(document);
  const quoted = vi.fn();
  const open: QuoteTarget = { threadId: 'shown', locked: false };
  const plan: Artifact = {
    id: 'p1',
    threadId: 'thread',
    kind: 'plan',
    title: 'Plan title',
    summary: 'Summary overview',
    text: '# Heading\n\nShip the **scheduler fix**.\n\n```ts\nconst ok = true;\n```\n',
    revision: 1,
    at: '2026-12-03T01:00:00Z',
  };
  const brief: Artifact = {
    ...plan,
    id: 'b1',
    kind: 'brief',
    title: 'Research brief',
    text: '# Brief\n\nKey **research finding**.\n',
  };

  function Box() {
    useQuoteRequests('shown', quoted);
    return null;
  }

  try {
    // 1. PlanPane (Plan): plain text -> Copy plan; code block -> Copy code + Copy plan;
    //    selection -> Copy (rich HTML + plain text) + Quote in message + Copy plan.
    await act(async () =>
      root.render(
        <>
          <Box />
          <PlanPane
            thread={makeThread()}
            plan={plan}
            view={() => {}}
            quoteTarget={open}
            openPalette={() => {}}
            saved={() => {}}
            trashed={() => {}}
            commands={createRef<EditorCommands>()}
            viewActions={null}
            changed={() => {}}
          />
          <Toast />
        </>,
      ),
    );
    await act(async () => {});
    const planPara = container.querySelector('.plan-preview .markdown p')!;
    const planCode = container.querySelector('.plan-preview .markdown-code-block pre code')!;
    expect((await rightClick(planPara)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy plan']);
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith(
      plan.text,
      expect.stringContaining('<strong>scheduler fix</strong>'),
    );

    expect((await rightClick(planCode)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy code', 'Copy plan']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('const ok = true;\n');

    const planPhrase = selectPhrase('scheduler fix', container.querySelector('.plan-preview')!);
    expect((await rightClick(planPhrase)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy plan']);
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith(
      'scheduler fix',
      '<strong>scheduler fix</strong>',
    );
    await rightClick(planPhrase);
    await act(async () => menuButtons()[1].click());
    expect(quoted).toHaveBeenCalledExactlyOnceWith('scheduler fix');

    // Locked quoteTarget omits Quote in message while keeping Copy and Copy plan.
    await act(async () =>
      root.render(
        <>
          <Box />
          <PlanPane
            thread={makeThread()}
            plan={plan}
            view={() => {}}
            quoteTarget={{ threadId: 'shown', locked: true }}
            openPalette={() => {}}
            saved={() => {}}
            trashed={() => {}}
            commands={createRef<EditorCommands>()}
            viewActions={null}
            changed={() => {}}
          />
        </>,
      ),
    );
    const lockedPhrase = selectPhrase('scheduler fix', container.querySelector('.plan-preview')!);
    expect((await rightClick(lockedPhrase)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Copy plan']);
    await dismissMenu();

    // 2. PlanPane (Brief): plain text -> Copy brief + the downloads; selected -> Copy + Quote in
    //    message + Copy brief + the downloads.
    document.getSelection()?.removeAllRanges();
    await act(async () =>
      root.render(
        <>
          <Box />
          <PlanPane
            key={brief.id}
            thread={makeThread()}
            plan={brief}
            view={() => {}}
            quoteTarget={open}
            openPalette={() => {}}
            saved={() => {}}
            trashed={() => {}}
            commands={createRef<EditorCommands>()}
            viewActions={null}
            changed={() => {}}
          />
        </>,
      ),
    );
    await act(async () => {});
    const briefPara = container.querySelector('.plan-preview .markdown p')!;
    expect((await rightClick(briefPara)).defaultPrevented).toBe(true);
    const downloads = ['Download as PDF', 'Download as Markdown'];
    expect(menuLabels()).toEqual(['Copy brief', ...downloads]);
    await dismissMenu();

    const briefPhrase = selectPhrase('research finding', container.querySelector('.plan-preview')!);
    expect((await rightClick(briefPhrase)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy brief', ...downloads]);
    await dismissMenu();

    // 3. Unified DocumentReader: plain text -> Copy document; code -> Copy code + Copy document;
    //    selected -> Copy + Quote in message + Copy document.
    document.getSelection()?.removeAllRanges();
    const readerText = '# Reader\n\nInspect **reader prose**.\n\n```sh\necho reader\n```\n';
    setReaderDocument({
      threadId: 'thread',
      itemId: 'reader-item-1',
      title: 'Reader',
      text: readerText,
      cwd: '/repo',
      host: null,
    });
    await act(async () =>
      root.render(
        <>
          <Box />
          <DocumentReader
            threadId="thread"
            itemId="reader-item-1"
            fallbackTitle="Reader"
            openDocument={() => {}}
            quoteTarget={open}
          />
        </>,
      ),
    );
    const readerPara = container.querySelector('.reader-preview .markdown p')!;
    const readerCode = container.querySelector('.reader-preview .markdown-code-block pre code')!;
    expect((await rightClick(readerPara)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy document']);
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith(
      readerText,
      expect.stringContaining('<strong>reader prose</strong>'),
    );

    expect((await rightClick(readerCode)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy code', 'Copy document']);
    await dismissMenu();

    const readerPhrase = selectPhrase('reader prose', container.querySelector('.reader-preview')!);
    expect((await rightClick(readerPhrase)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy document']);
    await dismissMenu();

    // 4. FileEditor Markdown preview: plain text -> Copy file; code -> Copy code + Copy file;
    //    selected -> Copy + Quote in message + Copy file.
    document.getSelection()?.removeAllRanges();
    const notesText = '# Notes\n\nPreview **body text**.\n\n```sh\necho hi\n```\n';
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'watch_document') {
        return { path: 'notes.md', content: notesText, hash: 'h1' };
      }
    });
    vi.mocked(workflow).mockImplementation(async (_threadId, operation) => {
      if (operation === 'thread_diff') {
        return {
          state: 'ready',
          base: { name: 'main' },
          truncated: false,
          files: [
            {
              path: 'src/lib.rs',
              status: 'modified',
              added: 1,
              removed: 0,
              content: 'text',
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 1,
                  newStart: 1,
                  newLines: 2,
                  lines: [' fn a() {}', '+fn b() {}'],
                },
              ],
            },
          ],
        };
      }
      return { plans: [] };
    });
    await act(async () =>
      root.render(
        <>
          <Box />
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
            quoteTarget={open}
          />
        </>,
      ),
    );
    const filePara = container.querySelector('.file-preview .markdown p')!;
    const fileCode = container.querySelector('.file-preview .markdown-code-block pre code')!;
    expect((await rightClick(filePara)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy file']);
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith(
      notesText,
      expect.stringContaining('<strong>body text</strong>'),
    );

    expect((await rightClick(fileCode)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy code', 'Copy file']);
    await dismissMenu();

    const filePhrase = selectPhrase('body text', container.querySelector('.file-preview')!);
    expect((await rightClick(filePhrase)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy file']);
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith('body text', '<strong>body text</strong>');

    // 5. ThreadChanges diff viewer: plain diff line -> Copy diff; selected -> Copy (plain text) +
    //    Quote in message + Copy diff; sidebar nav & file header buttons stay suppressed.
    document.getSelection()?.removeAllRanges();
    await act(async () =>
      root.render(
        <>
          <Box />
          <ThreadChanges thread={makeThread('diff-thread')} active quoteTarget={open} />
        </>,
      ),
    );
    await act(async () => {});
    const diffCode = container.querySelector('.changes-line code')!;
    expect((await rightClick(diffCode)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy diff']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('@@ -1,1 +1,2 @@\n fn a() {}\n+fn b() {}');

    vi.mocked(copyRichText).mockClear();
    const diffSel = selectPhrase('fn a()', diffCode);
    expect((await rightClick(diffSel)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy diff']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('fn a()');

    // The advertised Mod+E shortcut also works directly on ThreadChanges diff selections.
    selectPhrase('fn a()', diffCode);
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'e', ctrlKey: true, metaKey: true, bubbles: true }),
      );
    });
    expect(quoted).toHaveBeenLastCalledWith('fn a()');
    expect(copyRichText).not.toHaveBeenCalled();

    const diffNavButton = container.querySelector('.changes-files button')!;
    const diffFileHeader = container.querySelector('.changes-file-header')!;
    expect((await rightClick(diffNavButton)).defaultPrevented).toBe(true);
    expect((await rightClick(diffFileHeader)).defaultPrevented).toBe(true);
    expect(document.querySelector('[role="menu"]')).toBeNull();
  } finally {
    teardown();
  }
});

it('preserves native OS context menu on editable inputs and editable CodeMirror while suppressing non-editable chrome and handling read-only CodeMirror selections via ContentContextMenu', async () => {
  const teardown = installContextMenuGuard(document);
  const editableHost = document.createElement('div');
  const readonlyHost = document.createElement('div');
  container.append(editableHost, readonlyHost);
  const editableView = new EditorView({
    parent: editableHost,
    doc: 'fn main() {\n  println!("hi");\n}\n',
    extensions: [drawSelection()],
  });
  const readonlyView = new EditorView({
    parent: readonlyHost,
    doc: 'readonly line one\nreadonly line two\n',
    extensions: [drawSelection(), EditorView.editable.of(false), EditorState.readOnly.of(true)],
  });

  try {
    // 1. Editable CodeMirror: lines, text, and selection backgrounds keep native editing menu.
    const editableLine = editableHost.querySelector('.cm-line')!;
    const editableText = textNode('fn main()', editableLine);
    expect((await rightClick(editableText)).defaultPrevented).toBe(false);
    expect((await rightClick(editableLine)).defaultPrevented).toBe(false);

    selectPhrase('fn main()', editableLine);
    expect((await rightClick(editableText)).defaultPrevented).toBe(false);

    const selLayer = document.createElement('div');
    selLayer.className = 'cm-layer cm-selectionLayer';
    const selBg = document.createElement('div');
    selBg.className = 'cm-selectionBackground';
    selLayer.append(selBg);
    editableView.scrollDOM.append(selLayer);
    expect((await rightClick(selBg)).defaultPrevented).toBe(false);
    // Empty scroller outside `.cm-content` and `.cm-selectionLayer` stays suppressed.
    expect((await rightClick(editableView.scrollDOM)).defaultPrevented).toBe(true);

    // 2. Read-only CodeMirror (`contenteditable="false"`): guard suppresses native browser menu
    //    and gutters; inside ContentContextMenu, selecting text offers plain-text Copy.
    expect(readonlyView.contentDOM.getAttribute('contenteditable')).toBe('false');
    const roLines = readonlyHost.querySelectorAll('.cm-line');
    expect((await rightClick(roLines[0])).defaultPrevented).toBe(true);
    const gutter = document.createElement('div');
    gutter.className = 'cm-gutters';
    readonlyView.scrollDOM.append(gutter);
    expect((await rightClick(gutter)).defaultPrevented).toBe(true);

    // Read-only CodeMirror wrapped in app-level ContentContextMenu opens Copy on selection.
    const roMenuRef = createRef<ContentContextMenuHandle>();
    const roWrapperRef = createRef<HTMLDivElement>();
    await act(async () =>
      root.render(
        <div
          ref={roWrapperRef}
          onContextMenu={(event) => roMenuRef.current?.handleContextMenu(event)}
        >
          <div id="ro-slot" />
          <ContentContextMenu ref={roMenuRef} scroller={roWrapperRef} />
        </div>,
      ),
    );
    document.getElementById('ro-slot')!.append(readonlyHost);
    const roTarget = selectPhrase('readonly line one', roLines[0]);
    expect((await rightClick(roTarget)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('readonly line one');
    expect(copyRichText).not.toHaveBeenCalled();
  } finally {
    editableView.destroy();
    readonlyView.destroy();
    teardown();
  }
});

it('preserves native context menu on editable controls and suppresses browser Reload on app chrome with or without a selection elsewhere', async () => {
  await mountChat();
  const teardown = installContextMenuGuard(document);
  try {
    const composer = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    expect((await rightClick(composer)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    const input = document.createElement('input');
    const checkbox = document.createElement('input');
    checkbox.type = 'checkbox';
    const editableTrue = document.createElement('div');
    editableTrue.setAttribute('contenteditable', 'true');
    const editableChild = document.createElement('span');
    editableChild.textContent = 'Editable text';
    editableTrue.append(editableChild);
    const editableEmpty = document.createElement('div');
    editableEmpty.setAttribute('contenteditable', '');
    const editablePlain = document.createElement('div');
    editablePlain.setAttribute('contenteditable', 'plaintext-only');
    const editableFalse = document.createElement('div');
    editableFalse.setAttribute('contenteditable', 'false');
    const chromeButton = document.createElement('button');
    chromeButton.textContent = 'Chrome';
    document.body.append(
      input,
      checkbox,
      editableTrue,
      editableEmpty,
      editablePlain,
      editableFalse,
      chromeButton,
    );

    expect((await rightClick(input)).defaultPrevented).toBe(false);
    expect((await rightClick(editableTrue)).defaultPrevented).toBe(false);
    expect((await rightClick(editableChild.firstChild!)).defaultPrevented).toBe(false);
    expect((await rightClick(editableEmpty)).defaultPrevented).toBe(false);
    expect((await rightClick(editablePlain)).defaultPrevented).toBe(false);

    // Editable control nested inside transcript keeps native menu.
    const message = container.querySelector('.message.assistant')!;
    const inlineTextarea = document.createElement('textarea');
    inlineTextarea.value = 'Draft note';
    message.append(inlineTextarea);
    expect((await rightClick(inlineTextarea)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Suppress app chrome both without a selection AND while text is selected in chat.
    const spacer = container.querySelector('.messages-spacer')!;
    const copyMsgBtn = container.querySelector('.copy-message')!;
    for (const withSelection of [false, true]) {
      if (withSelection) selectPhrase('scheduler loop');
      else document.getSelection()?.removeAllRanges();
      expect((await rightClick(checkbox)).defaultPrevented).toBe(true);
      expect((await rightClick(editableFalse)).defaultPrevented).toBe(true);
      expect((await rightClick(chromeButton)).defaultPrevented).toBe(true);
      expect((await rightClick(spacer)).defaultPrevented).toBe(true);
      expect((await rightClick(copyMsgBtn)).defaultPrevented).toBe(true);
      expect(document.querySelector('[role="menu"]')).toBeNull();
    }
  } finally {
    teardown();
  }
});

it('handles app-level fallback ContentContextMenu on ApprovalPanel commands and ThirdPartyLicenses selections while suppressing action buttons', async () => {
  const teardown = installContextMenuGuard(document);
  const preformattedLicense = '    MIT License\n\n\nPermission is hereby granted.\n';
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'third_party_notices') return preformattedLicense;
  });

  function AppShell({ children }: { children: React.ReactNode }) {
    const menu = useRef<ContentContextMenuHandle>(null);
    return (
      <div onContextMenu={(event) => menu.current?.handleContextMenu(event)}>
        {children}
        <ContentContextMenu ref={menu} fail={fail} />
      </div>
    );
  }

  try {
    await act(async () =>
      root.render(
        <AppShell>
          <ApprovalPanel
            threadId="thread"
            items={[
              {
                id: 'ap-1',
                threadId: 'thread',
                kind: 'approval',
                state: 'pending',
                text: 'cargo test --workspace',
                tool: {
                  name: 'bash',
                  arguments: JSON.stringify({
                    command: 'cargo test --workspace',
                    description: 'Run workspace tests',
                  }),
                },
                request: { id: 'req-1', question: false, reason: 'shell' },
              },
            ]}
            fail={fail}
          />
          <ThirdPartyLicenses />
        </AppShell>,
      ),
    );
    await act(async () => {});

    // Unselected approval command opens Copy command (excluding decorative `$ ` prompt),
    // and its description paragraph offers Copy text.
    const approvalPre = container.querySelector('.approval-command pre')!;
    expect((await rightClick(approvalPre)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy command']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('cargo test --workspace');

    const approvalDesc = container.querySelector('.approval-description')!;
    expect((await rightClick(approvalDesc)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('Run workspace tests');

    // Allow/Decline buttons remain suppressed with no menu.
    const approvalBtn = container.querySelector('.approval-actions button')!;
    expect((await rightClick(approvalBtn)).defaultPrevented).toBe(true);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Direct preformatted fidelity check: leading indentation, consecutive blank lines, and trailing newline preserved
    // both on a direct <pre> root AND when nested inside a wrapper like Daily's .daily-file-preview.
    const rawPre = document.createElement('pre');
    rawPre.textContent = '    indented first line\n\n\nnext line\n';
    expect(elementClipboard(rawPre)).toEqual({ plain: '    indented first line\n\n\nnext line\n' });
    const nestedPreview = document.createElement('div');
    nestedPreview.className = 'daily-file-preview';
    nestedPreview.append(rawPre.cloneNode(true));
    expect(elementClipboard(nestedPreview)).toEqual({
      plain: '    indented first line\n\n\nnext line\n',
    });

    // Unselected plain text in ThirdPartyLicenses preserves leading indentation and blank lines.
    const licensePre = container.querySelector('.third-party-notices pre')!;
    document.getSelection()?.removeAllRanges();
    expect((await rightClick(licensePre)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('    MIT License\n\n\nPermission is hereby granted.');

    // Selected text in ThirdPartyLicenses opens plain-text Copy + Copy text.
    const licenseTarget = selectPhrase('MIT License', licensePre);
    expect((await rightClick(licenseTarget)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('MIT License');

    // Secondary Markdown surface (e.g. Daily / NeedsYou / DecisionDock / Instructions) on plain prose
    // opens Copy text with clean semantic HTML + plain text, while surrounding non-content chrome stays suppressed.
    await act(async () =>
      root.render(
        <AppShell>
          <div className="need-brief">
            <div className="markdown">
              <Markdown text="Review **canaries** before shipping." cwd="/repo" />
            </div>
          </div>
          <p className="document-error" role="alert">
            Could not read file: permission denied
          </p>
          <div className="empty-chrome">
            <span>Sidebar chrome</span>
          </div>
        </AppShell>,
      ),
    );
    document.getSelection()?.removeAllRanges();
    const needPara = container.querySelector('.need-brief .markdown p')!;
    expect((await rightClick(needPara)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyRichText).toHaveBeenLastCalledWith(
      'Review canaries before shipping.',
      expect.stringContaining('<strong>canaries</strong>'),
    );

    const docError = container.querySelector('.document-error')!;
    expect((await rightClick(docError)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('Could not read file: permission denied');

    const chromeSpan = container.querySelector('.empty-chrome span')!;
    expect((await rightClick(chromeSpan)).defaultPrevented).toBe(true);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Expanded Daily text attachment (.daily-file-preview > pre) preserves indentation, blank lines,
    // and trailing newline whether right-clicking the <pre> or its wrapper div.
    const dailyText = '    first\n\n\nnext\n';
    await act(async () =>
      root.render(
        <AppShell>
          <div className="daily-file-preview">
            <pre>{dailyText}</pre>
          </div>
        </AppShell>,
      ),
    );
    document.getSelection()?.removeAllRanges();
    const dailyWrapper = container.querySelector('.daily-file-preview')!;
    const dailyPre = dailyWrapper.querySelector('pre')!;
    expect((await rightClick(dailyPre)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith(dailyText);

    expect((await rightClick(dailyWrapper)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith(dailyText);

    // Mixed Daily Markdown attachment starting with an indented fenced code block followed by prose:
    // right-clicking the paragraph and choosing Copy text preserves the code block's leading indentation
    // in text/plain alongside clean semantic HTML.
    await act(async () =>
      root.render(
        <AppShell>
          <div className="daily-file-preview">
            <div className="markdown">
              <Markdown
                text={'```ts\n    const indented = 1;\n```\n\nFollow-up **note**. '}
                cwd="/repo"
              />
            </div>
          </div>
        </AppShell>,
      ),
    );
    document.getSelection()?.removeAllRanges();
    const mixedPara = container.querySelector('.daily-file-preview .markdown p')!;
    expect((await rightClick(mixedPara)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    const [mixedPlain, mixedHtml] = vi.mocked(copyRichText).mock.lastCall!;
    expect(mixedPlain).toMatch(/^ {4}const indented = 1;\n\nFollow-up note\./);
    expect(mixedHtml).toContain('    const indented = 1;');
    expect(mixedHtml).toContain('<strong>note</strong>');

    // Portalled dialogs rendered into document.body (outside .app) keep custom Copy on selections
    // and Copy text on preformatted notes/diagnostics while preserving native menus on editable inputs.
    const releaseNotes = '    v2.1.0\n\n\n- fixed portals\n';
    await act(async () =>
      root.render(
        <AppShell>
          {createPortal(
            <div className="modal-backdrop">
              <form className="modal" role="dialog" aria-modal="true" aria-label="Change workspace">
                <p className="muted">Current: /Users/dev/project</p>
                <input aria-label="Workspace" defaultValue="/Users/dev/project" />
              </form>
            </div>,
            document.body,
          )}
          {createPortal(
            <dialog open aria-label="Release notes">
              <pre className="update-notes">{releaseNotes}</pre>
            </dialog>,
            document.body,
          )}
        </AppShell>,
      ),
    );
    const portalPath = document.body.querySelector('form[role="dialog"] p.muted')!;
    expect(container.contains(portalPath)).toBe(false);
    document.getSelection()?.removeAllRanges();
    expect((await rightClick(portalPath)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('Current: /Users/dev/project');

    const selectedPath = selectPhrase('/Users/dev/project', portalPath);
    expect((await rightClick(selectedPath)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Copy text']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('/Users/dev/project');

    const portalInput = document.body.querySelector('form[role="dialog"] input')!;
    expect((await rightClick(portalInput)).defaultPrevented).toBe(false);

    document.getSelection()?.removeAllRanges();
    const notesPre = document.body.querySelector('dialog[open] pre.update-notes')!;
    expect(container.contains(notesPre)).toBe(false);
    expect((await rightClick(notesPre)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy text']);
    expect(document.body.querySelector('dialog[open] [role="menu"]')).not.toBeNull();
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith(releaseNotes);

    // Keyboard-invoked context menu (clientX=0, clientY=0) anchors to the target/selection rect
    // rather than opening at the top-left (0, 0) window corner.
    vi.spyOn(notesPre, 'getBoundingClientRect').mockReturnValue({
      x: 240,
      y: 180,
      left: 240,
      top: 180,
      right: 480,
      bottom: 210,
      width: 240,
      height: 30,
      toJSON: () => ({}),
    });
    const kbEvent = new MouseEvent('contextmenu', {
      bubbles: true,
      cancelable: true,
      button: 0,
      clientX: 0,
      clientY: 0,
    });
    await act(async () => {
      notesPre.dispatchEvent(kbEvent);
    });
    expect(kbEvent.defaultPrevented).toBe(true);
    const menuEl = document.querySelector<HTMLElement>('[role="menu"]')!;
    expect(menuEl).not.toBeNull();
    expect(Number.parseInt(menuEl.style.left, 10)).toBeGreaterThanOrEqual(200);
    expect(Number.parseInt(menuEl.style.top, 10)).toBeGreaterThanOrEqual(180);

    // InlineDiff inside an edit approval offers Copy diff on plain lines and Copy + Copy diff on selection.
    await act(async () =>
      root.render(
        <AppShell>
          <ApprovalPanel
            threadId="thread"
            items={[
              {
                id: 'ap-edit',
                threadId: 'thread',
                kind: 'approval',
                state: 'pending',
                text: 'edit_file',
                tool: {
                  name: 'edit_file',
                  arguments: JSON.stringify({
                    path: 'src/lib.rs',
                    old_string: 'const a = 1;\n',
                    new_string: 'const a = 2;\n',
                  }),
                },
                request: { id: 'req-2', question: false, reason: 'edits' },
              },
            ]}
            fail={fail}
          />
        </AppShell>,
      ),
    );
    document.getSelection()?.removeAllRanges();
    const inlineDiffLine = container.querySelector('.inline-diff .diff-line code')!;
    expect((await rightClick(inlineDiffLine)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy diff']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('-const a = 1;\n+const a = 2;');

    const inlineDiffSel = selectPhrase('const a = 1;', inlineDiffLine);
    expect((await rightClick(inlineDiffSel)).defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy', 'Copy diff']);
    await act(async () => menuButtons()[0].click());
    expect(copyText).toHaveBeenLastCalledWith('const a = 1;');
  } finally {
    teardown();
  }
});

it('offers table actions and rich selection copy inside an expanded MarkdownTable lightbox', async () => {
  const observers: ResizeObserverCallback[] = [];
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(cb: ResizeObserverCallback) {
        observers.push(cb);
      }
      observe() {}
      disconnect() {}
    },
  );
  await mountChat();
  await act(async () => vi.dynamicImportSettled());
  const tableRegion = container.querySelector<HTMLDivElement>('.markdown-table')!;
  Object.defineProperty(tableRegion, 'scrollWidth', { configurable: true, value: 800 });
  Object.defineProperty(tableRegion, 'clientWidth', { configurable: true, value: 300 });
  await act(async () => {
    for (const cb of observers) cb([], {} as ResizeObserver);
  });
  const expandBtn = container.querySelector<HTMLButtonElement>(
    'button[aria-label="Expand table"]',
  )!;
  expect(expandBtn).not.toBeNull();
  await act(async () => expandBtn.click());

  const lightbox = document.querySelector<HTMLDivElement>('.table-lightbox-content')!;
  expect(lightbox).not.toBeNull();
  const lightboxCell = lightbox.querySelector('td')!;
  document.getSelection()?.removeAllRanges();
  expect((await rightClick(lightboxCell)).defaultPrevented).toBe(true);
  expect(menuLabels()).toEqual(['Copy as Markdown', 'Copy for spreadsheet (TSV)']);
  await act(async () => menuButtons()[0].click());
  expect(copyText).toHaveBeenLastCalledWith(expect.stringContaining('| Field | Value |'));

  const selectedCell = selectPhrase('Owner', lightbox);
  expect((await rightClick(selectedCell)).defaultPrevented).toBe(true);
  expect(menuLabels()).toEqual(['Copy', 'Copy as Markdown', 'Copy for spreadsheet (TSV)']);
  await act(async () => menuButtons()[0].click());
  expect(copyText).toHaveBeenLastCalledWith('Owner');
});

it('keeps composer history untouched, selection intact, and focus preserved across ArrowUp and Escape', async () => {
  await mountChat(
    [
      {
        id: 'user-1',
        threadId: 'thread-keyboard',
        kind: 'user',
        state: 'complete',
        text: 'Previous prompt in history',
      },
      {
        id: 'reply-1',
        threadId: 'thread-keyboard',
        kind: 'assistant',
        state: 'complete',
        text: replyText,
      },
    ],
    defaultConfig,
    { id: 'thread-keyboard' },
  );

  const target = selectPhrase('scheduler loop');
  const composer = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  composer.focus();
  expect(composer.value).toBe('');

  await rightClick(target);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);

  // ArrowUp enters the menu from the bottom without recalling history into the empty composer.
  await act(async () => {
    composer.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }),
    );
  });
  expect(composer.value).toBe('');
  const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
  const activeItem = document.querySelector<HTMLElement>('[role="menuitem"][data-active="true"]')!;
  expect(document.activeElement).toBe(menu);
  expect(activeItem.textContent).toBe('Copy message');
  expect(menu.getAttribute('aria-activedescendant')).toBe(activeItem.id);
  expect(document.getSelection()?.toString()).toBe('scheduler loop');

  // Escape dismisses the menu while restoring composer focus and preserving the text selection.
  await act(async () => {
    menu.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
  });
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(composer.value).toBe('');
  expect(document.activeElement).toBe(composer);
  expect(document.getSelection()?.toString()).toBe('scheduler loop');
});

it('swallows Enter, pointer-leave Enter, and Cmd+Enter without submitting a focused nonempty composer draft', async () => {
  await mountChat(
    [
      {
        id: 'reply-1',
        threadId: 'thread-draft-guard',
        kind: 'assistant',
        state: 'complete',
        text: replyText,
      },
    ],
    defaultConfig,
    { id: 'thread-draft-guard', draft: 'Draft that must not send' },
  );

  const composer = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  composer.focus();
  expect(composer.value).toBe('Draft that must not send');
  const paragraph = container.querySelector('.message.assistant .markdown p')!;

  // 1. Open menu with a draft focused, press Enter without navigating.
  await rightClick(paragraph);
  expect(menuLabels()).toEqual(['Copy message']);
  const enter1 = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  await act(async () => {
    composer.dispatchEvent(enter1);
  });
  expect(enter1.defaultPrevented).toBe(true);
  expect(composer.value).toBe('Draft that must not send');
  expect(document.querySelector('[role="menu"]')).not.toBeNull();

  // 2. Navigate, hover an item, move pointer away, then press Enter.
  await act(async () => {
    composer.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }),
    );
  });
  const item = menuButtons()[0];
  await act(async () => {
    item.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    item.dispatchEvent(new MouseEvent('mouseout', { bubbles: true }));
  });
  expect(document.querySelector('[role="menuitem"][data-active="true"]')).toBeNull();
  const enter2 = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  await act(async () => {
    document.activeElement!.dispatchEvent(enter2);
  });
  expect(enter2.defaultPrevented).toBe(true);
  expect(composer.value).toBe('Draft that must not send');
  expect(document.querySelector('[role="menu"]')).not.toBeNull();

  // 3. Navigate, then press Cmd+Enter.
  await act(async () => {
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }),
    );
  });
  const cmdEnter = new KeyboardEvent('keydown', {
    key: 'Enter',
    metaKey: true,
    bubbles: true,
    cancelable: true,
  });
  await act(async () => {
    document.activeElement!.dispatchEvent(cmdEnter);
  });
  expect(cmdEnter.defaultPrevented).toBe(true);
  expect(composer.value).toBe('Draft that must not send');
  expect(document.querySelector('[role="menu"]')).not.toBeNull();
});

it('closes the menu and runs the advertised Copy and Quote shortcuts so composer typing is never intercepted', async () => {
  await mountChat(undefined, defaultConfig, { id: 'thread-menu-shortcuts' });
  const target = selectPhrase('scheduler loop');

  // 1. Pressing Mod+C while the menu is open closes the menu, copies rich HTML + plain text,
  //    and leaves the selection intact.
  await rightClick(target);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
  const copyKey = new KeyboardEvent('keydown', {
    key: 'c',
    ctrlKey: true,
    metaKey: true,
    bubbles: true,
    cancelable: true,
  });
  await act(async () => {
    window.dispatchEvent(copyKey);
  });
  expect(copyKey.defaultPrevented).toBe(true);
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(copyRichText).toHaveBeenLastCalledWith(
    'scheduler loop',
    '<strong>scheduler loop</strong>',
  );
  expect(document.getSelection()?.toString()).toBe('scheduler loop');

  // 2. Pressing the Quote shortcut (Mod+E) while the menu is open routes through the same
  //    close-and-run path: menu closes, quote lands in the focused composer, and Space/Enter
  //    in the composer work normally without menu interception.
  await rightClick(target);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
  const quoteKey = new KeyboardEvent('keydown', {
    key: 'e',
    ctrlKey: true,
    metaKey: true,
    bubbles: true,
    cancelable: true,
  });
  await act(async () => {
    window.dispatchEvent(quoteKey);
  });
  expect(quoteKey.defaultPrevented).toBe(true);
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.getSelection()?.toString() ?? '').toBe('');

  const composer = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  expect(composer.value).toBe('> scheduler loop\n\n');
  expect(document.activeElement).toBe(composer);

  const spaceKey = new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true });
  const enterKey = new KeyboardEvent('keydown', {
    key: 'Enter',
    shiftKey: true,
    bubbles: true,
    cancelable: true,
  });
  await act(async () => {
    composer.dispatchEvent(spaceKey);
    composer.dispatchEvent(enterKey);
  });
  expect(spaceKey.defaultPrevented).toBe(false);
  expect(enterKey.defaultPrevented).toBe(false);

  // 3. When the focused composer holds its own selected text (e.g. after Mod+A), Mod+C dismisses
  //    the menu and leaves native copy to the composer instead of copying the transcript selection.
  vi.mocked(copyRichText).mockClear();
  const reselected = selectPhrase('scheduler loop');
  await rightClick(reselected);
  expect(menuLabels()).toEqual(['Copy', 'Quote in message', 'Copy message']);
  composer.focus();
  composer.setSelectionRange(0, composer.value.length);
  const composerCopyKey = new KeyboardEvent('keydown', {
    key: 'c',
    ctrlKey: true,
    metaKey: true,
    bubbles: true,
    cancelable: true,
  });
  await act(async () => {
    composer.dispatchEvent(composerCopyKey);
  });
  expect(composerCopyKey.defaultPrevented).toBe(false);
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(copyRichText).not.toHaveBeenCalled();

  // 4. Pressing an application shortcut like Focus composer (Cmd/Ctrl+L) — or any shortcut that
  //    transfers focus to the composer — dismisses the menu without preventing the shortcut,
  //    so subsequent Space and Enter keys in the composer work normally.
  composer.blur();
  const focusComposerListener = (event: KeyboardEvent) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'l') {
      event.preventDefault();
      composer.focus();
    }
  };
  window.addEventListener('keydown', focusComposerListener);
  try {
    const plainPara = container.querySelector('.message.assistant .markdown p')!;
    document.getSelection()?.removeAllRanges();
    await rightClick(plainPara);
    expect(menuLabels()).toEqual(['Copy message']);

    // Pressing bare Meta/Control before a chord keeps the menu open.
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'Meta',
          metaKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(document.querySelector('[role="menu"]')).not.toBeNull();

    // Pressing Focus composer (Cmd/Ctrl+L) closes the menu and focuses the composer.
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'l',
          ctrlKey: true,
          metaKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(document.activeElement).toBe(composer);

    const spaceAfterFocus = new KeyboardEvent('keydown', {
      key: ' ',
      bubbles: true,
      cancelable: true,
    });
    const enterAfterFocus = new KeyboardEvent('keydown', {
      key: 'Enter',
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    await act(async () => {
      composer.dispatchEvent(spaceAfterFocus);
      composer.dispatchEvent(enterAfterFocus);
    });
    expect(spaceAfterFocus.defaultPrevented).toBe(false);
    expect(enterAfterFocus.defaultPrevented).toBe(false);

    // Programmatic focus transfer outside the menu (e.g. from another shortcut) also closes it.
    composer.blur();
    await rightClick(plainPara);
    expect(menuLabels()).toEqual(['Copy message']);
    await act(async () => {
      composer.focus();
    });
    expect(document.querySelector('[role="menu"]')).toBeNull();
  } finally {
    window.removeEventListener('keydown', focusComposerListener);
  }
});
