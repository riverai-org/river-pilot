// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { EditorState } from '@codemirror/state';
import { drawSelection, EditorView } from '@codemirror/view';
import { workflow } from '../src/api';
import { copyRichText, copyText } from '../src/clipboard';
import { installContextMenuGuard } from '../src/ContentContextMenu';
import type { EditorCommands } from '../src/editorCommands';
import FileEditor from '../src/FileEditor';
import { OpenThread, ThreadDirectory, ThreadTitles } from '../src/hooks';
import { PlanPane } from '../src/PlanPane';
import { type QuoteTarget } from '../src/QuoteSelection';
import { ThreadChanges } from '../src/ThreadChanges';
import { ThreadChat } from '../src/ThreadChat';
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
    parseDocumentMarkdown: async (text: string) => parseMarkdownTree(text),
  };
});
vi.mock('../src/PlanEditor', () => ({
  default: ({ initialValue }: { initialValue: string }) => (
    <div className="plan-editor-stub">{initialValue}</div>
  ),
}));

const fail = vi.fn();

const replyText = [
  'Check the scheduler loop in `src/main.rs` and [Docs](https://docs.rs/tokio).',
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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.body.replaceChildren();
  document.getSelection()?.removeAllRanges();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('yields to the native OS context menu when right-clicking selected text in chat prose, code blocks, tool output, and tables', async () => {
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
        text: replyText,
      },
    ]);

    // 1. Selected prose in chat message: neither ContentContextMenu nor the document guard prevents default.
    const proseTarget = selectPhrase('scheduler loop');
    const proseEvent = await rightClick(proseTarget);
    expect(proseEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(document.getSelection()?.toString()).toBe('scheduler loop');

    // 2. Selected code inside a fenced code block yields to native OS menu.
    const code = container.querySelector('.markdown-code-block pre code')!;
    const codeTarget = selectPhrase('retries', code);
    const codeEvent = await rightClick(codeTarget);
    expect(codeEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 3. Selected text inside an expanded tool block yields to native OS menu.
    await act(async () => {
      const details = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.run-header')!.click();
    });
    const outputPre = container.querySelector('.run-output')!;
    const toolTarget = selectPhrase('12 passed', outputPre);
    const toolEvent = await rightClick(toolTarget);
    expect(toolEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 4. Selected text inside a Markdown table yields to native OS menu.
    const tableTarget = selectPhrase('repository', container.querySelector('table')!);
    const tableEvent = await rightClick(tableTarget);
    expect(tableEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();
  } finally {
    teardown();
  }
});

it('yields to the native OS context menu when right-clicking selected text inside or spanning a link, while unselected links still open LinkContextMenu', async () => {
  const teardown = installContextMenuGuard(document);
  try {
    await mountChat([
      {
        id: 'reply-1',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: 'Check `src/main.rs`, [Docs](https://docs.rs/tokio), and [@Other thread](thread:other-thread).',
      },
    ]);

    const webLink = container.querySelector<HTMLAnchorElement>('a.web-link')!;
    const fileLink = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;

    // Selecting text inside a web link and right-clicking it yields to the native OS menu.
    selectPhrase('Docs', webLink);
    const selectedWebEvent = await rightClick(webLink);
    expect(selectedWebEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // While "Docs" is selected, right-clicking an UNSELECTED file link still opens LinkContextMenu.
    const unselectedFileEvent = await rightClick(fileLink);
    expect(unselectedFileEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy path');

    // Dismiss menu, select spanning prose + file link, and right-click the selected file link.
    await act(async () => {
      document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    });
    selectRange([textNode('Check'), 0], [textNode('src/main.rs', fileLink), 'src/main.rs'.length]);
    const spannedFileEvent = await rightClick(fileLink);
    expect(spannedFileEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Selecting text inside a thread chip and right-clicking it yields to the native OS menu.
    selectPhrase('Other thread', threadChip);
    const selectedThreadEvent = await rightClick(threadChip);
    expect(selectedThreadEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Right-clicking an unselected web link while thread chip is selected still opens LinkContextMenu.
    const unselectedWebEvent = await rightClick(webLink);
    expect(unselectedWebEvent.defaultPrevented).toBe(true);
    expect(document.querySelectorAll('[role="menu"]').length).toBe(1);
    expect(menuLabels()).toContain('Copy URL');
    expect(menuLabels()).not.toContain('Copy message');
  } finally {
    teardown();
  }
});

it('uses selection client rects when available so unselected text in the same paragraph still gets ContentContextMenu', async () => {
  const teardown = installContextMenuGuard(document);
  try {
    await mountChat();
    const paragraph = container.querySelector('.message.assistant .markdown p')!;
    selectPhrase('scheduler loop', paragraph);
    // Selection spans x: [100..220], y: [50..66].
    Range.prototype.getClientRects = () =>
      [new DOMRect(100, 50, 120, 16)] as unknown as DOMRectList;

    // Right-clicking INSIDE the selection rect yields to native OS menu.
    const insideEvent = await rightClick(paragraph, { clientX: 150, clientY: 58 });
    expect(insideEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Right-clicking OUTSIDE the selection rect in the exact same <p> opens Copy message.
    const outsideEvent = await rightClick(paragraph, { clientX: 20, clientY: 58 });
    expect(outsideEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy message']);
  } finally {
    teardown();
  }
});

it('shows Copy message on unselected prose, Copy code on unselected code blocks, and Copy command/output on unselected tool blocks even when text is selected elsewhere', async () => {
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
        text: replyText,
      },
    ]);

    // Select text in Message 1, then right-click Message 2 (unselected).
    selectPhrase('context menu', container.querySelector('.message.user')!);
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

    // Unselected fenced code block: Copy code + Copy message.
    const code = container.querySelector('.markdown-code-block pre code')!;
    const codeEvent = await rightClick(code);
    expect(codeEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy code', 'Copy message']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyText).toHaveBeenLastCalledWith('export const retries = 3;\n');

    // Clear selection and check user message Copy message.
    document.getSelection()?.removeAllRanges();
    const userParagraph = container.querySelector('.message.user .markdown p')!;
    const userEvent = await rightClick(userParagraph);
    expect(userEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy message']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyRichText).toHaveBeenLastCalledWith(
      'Fix the **context menu** bug.',
      '<p>Fix the <strong>context menu</strong> bug.</p>',
    );

    // Unselected expanded bash tool block: Copy command & Copy output.
    await act(async () => {
      const details = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.run-header')!.click();
    });
    const commandPre = container.querySelector('.run-command')!;
    await rightClick(commandPre);
    expect(menuLabels()).toEqual(['Copy command']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyText).toHaveBeenLastCalledWith('cargo test --lib');

    const outputPre = container.querySelector('.run-output')!;
    await rightClick(outputPre);
    expect(menuLabels()).toEqual(['Copy output']);
    await act(async () => {
      menuButtons()[0].click();
    });
    expect(copyText).toHaveBeenLastCalledWith('test result: ok. 12 passed');
  } finally {
    teardown();
  }
});

it('allows native OS context menu on selected text in file viewer CodeMirror (editable, read-only, selection layer, and Live Preview blocks)', async () => {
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
    doc: 'readonly line one\nreadonly line two\nreadonly line three\n',
    extensions: [drawSelection(), EditorView.editable.of(false), EditorState.readOnly.of(true)],
  });

  try {
    // 1. Editable CodeMirror: right-clicking selected text in .cm-line or Text node yields to native menu.
    const editableLine = editableHost.querySelector('.cm-line')!;
    const editableText = textNode('fn main()', editableLine);
    selectPhrase('fn main()', editableLine);
    expect((await rightClick(editableText)).defaultPrevented).toBe(false);
    expect((await rightClick(editableLine)).defaultPrevented).toBe(false);

    // 2. Editable CodeMirror: right-clicking .cm-selectionBackground / .cm-scroller (outside .cm-content)
    //    while text is selected in that editor ALSO yields to native menu.
    const selLayer = document.createElement('div');
    selLayer.className = 'cm-layer cm-selectionLayer';
    const selBg = document.createElement('div');
    selBg.className = 'cm-selectionBackground';
    vi.spyOn(selBg, 'getBoundingClientRect').mockReturnValue(new DOMRect(100, 60, 100, 30));
    selLayer.append(selBg);
    editableView.scrollDOM.append(selLayer);
    expect((await rightClick(selBg, { clientX: 120, clientY: 75 })).defaultPrevented).toBe(false);
    expect(
      (await rightClick(editableView.scrollDOM, { clientX: 120, clientY: 75 })).defaultPrevented,
    ).toBe(false);
    // Empty scroller far below the selection stays prevented (no stray Reload menu).
    expect(
      (await rightClick(editableView.scrollDOM, { clientX: 120, clientY: 400 })).defaultPrevented,
    ).toBe(true);

    // 3. Read-only CodeMirror (contenteditable="false"): right-clicking selected text yields to native menu,
    //    while right-clicking unselected read-only text stays prevented (no browser Reload).
    expect(readonlyView.contentDOM.getAttribute('contenteditable')).toBe('false');
    const roLines = readonlyHost.querySelectorAll('.cm-line');
    selectPhrase('readonly line one', roLines[0]);
    expect((await rightClick(textNode('readonly line one', roLines[0]))).defaultPrevented).toBe(
      false,
    );
    expect((await rightClick(roLines[1])).defaultPrevented).toBe(true);

    // 3b. Read-only CodeMirror multi-selection: secondary selection background inside `.cm-content`
    //     yields to native OS menu even when DOM Selection points to another line OR is collapsed!
    const roSelLayer = document.createElement('div');
    roSelLayer.className = 'cm-layer cm-selectionLayer';
    const roPrimaryBg = document.createElement('div');
    roPrimaryBg.className = 'cm-selectionBackground';
    vi.spyOn(roPrimaryBg, 'getBoundingClientRect').mockReturnValue(new DOMRect(100, 40, 120, 18));
    const roSecondaryBg = document.createElement('div');
    roSecondaryBg.className = 'cm-selectionBackground';
    vi.spyOn(roSecondaryBg, 'getBoundingClientRect').mockReturnValue(
      new DOMRect(100, 100, 120, 18),
    );
    roSelLayer.append(roPrimaryBg, roSecondaryBg);
    readonlyView.scrollDOM.append(roSelLayer);

    // Main DOM selection is on line 0; right-clicking secondary selection on line 2 (`.cm-line`
    // and its Text node inside `.cm-content`) yields to native OS menu, while unselected line 1 stays prevented.
    selectPhrase('readonly line one', roLines[0]);
    expect((await rightClick(roLines[2], { clientX: 150, clientY: 108 })).defaultPrevented).toBe(
      false,
    );
    expect(
      (
        await rightClick(textNode('readonly line three', roLines[2]), {
          clientX: 150,
          clientY: 108,
        })
      ).defaultPrevented,
    ).toBe(false);
    expect((await rightClick(roLines[1], { clientX: 150, clientY: 74 })).defaultPrevented).toBe(
      true,
    );

    // Main DOM cursor is collapsed on line 0, while a secondary non-empty selection remains on line 2:
    // right-clicking line 2 inside `.cm-content` still yields to native OS menu, while line 0 stays prevented.
    roPrimaryBg.remove();
    const collapsedCursor = document.createRange();
    collapsedCursor.setStart(textNode('readonly line one', roLines[0]), 0);
    collapsedCursor.collapse(true);
    document.getSelection()!.removeAllRanges();
    document.getSelection()!.addRange(collapsedCursor);
    expect(document.getSelection()?.isCollapsed).toBe(true);
    expect((await rightClick(roLines[2], { clientX: 150, clientY: 108 })).defaultPrevented).toBe(
      false,
    );
    expect((await rightClick(roLines[0], { clientX: 150, clientY: 48 })).defaultPrevented).toBe(
      true,
    );

    // 4. Nested `contenteditable="false"` island inside an editable ancestor (as CodeMirror
    //    Live Preview creates for rendered BlockWidgets): selected text inside the island yields
    //    to the native OS menu, while unselected chrome buttons and unselected island text stay prevented.
    const editableHostIsland = document.createElement('div');
    editableHostIsland.setAttribute('contenteditable', 'true');
    const blockWidget = document.createElement('div');
    blockWidget.className = 'cm-lp-block markdown';
    blockWidget.setAttribute('contenteditable', 'false');
    const blockPara = document.createElement('p');
    blockPara.textContent = 'Rendered block text';
    const blockBtn = document.createElement('button');
    blockBtn.textContent = 'Copy';
    blockWidget.append(blockPara, blockBtn);
    editableHostIsland.append(blockWidget);
    container.append(editableHostIsland);

    selectPhrase('Rendered block', blockPara);
    expect((await rightClick(blockPara)).defaultPrevented).toBe(false);
    expect((await rightClick(blockBtn)).defaultPrevented).toBe(true);
    document.getSelection()?.removeAllRanges();
    expect((await rightClick(blockPara)).defaultPrevented).toBe(true);
  } finally {
    editableView.destroy();
    readonlyView.destroy();
    teardown();
  }
});

it('yields to native OS menu on selected text in rendered FileEditor Markdown preview, PlanPane/Brief preview, and ThreadChanges diff viewer while keeping unselected Copy code', async () => {
  const teardown = installContextMenuGuard(document);
  const open: QuoteTarget = { threadId: 'shown', locked: false };
  const plan: Artifact = {
    id: 'p1',
    threadId: 'thread',
    kind: 'plan',
    title: 'Plan title',
    summary: 'Summary',
    text: '# Heading\n\nShip the scheduler fix.\n\n```ts\nconst ok = true;\n```\n',
    revision: 1,
    at: '2026-12-03T01:00:00Z',
  };
  const brief: Artifact = {
    ...plan,
    id: 'b1',
    kind: 'brief',
    title: 'Research brief',
    text: '# Brief\n\nKey research finding.\n',
  };

  try {
    // 1. PlanPane preview: unselected code block opens Copy code; selected prose yields to native OS menu.
    await act(async () =>
      root.render(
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
        />,
      ),
    );
    await act(async () => {});
    const code = container.querySelector('.plan-preview .markdown-code-block pre code')!;
    const codeEvent = await rightClick(code);
    expect(codeEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy code']);

    const planPhrase = selectPhrase('scheduler fix', container.querySelector('.plan-preview')!);
    const planSelectedEvent = await rightClick(planPhrase);
    expect(planSelectedEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 2. Brief preview: selected text yields to native OS menu.
    await act(async () =>
      root.render(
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
        />,
      ),
    );
    await act(async () => {});
    const briefPhrase = selectPhrase(
      'Key research finding',
      container.querySelector('.plan-preview')!,
    );
    expect((await rightClick(briefPhrase)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 3. FileEditor Markdown preview: unselected code block opens Copy code; selected text yields to native OS menu.
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'watch_document') {
        return {
          path: 'notes.md',
          content: '# Notes\n\nPreview body text.\n\n```sh\necho hi\n```\n',
          hash: 'h1',
        };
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
        />,
      ),
    );
    const fileCode = container.querySelector('.file-preview .markdown-code-block pre code')!;
    const fileCodeEvent = await rightClick(fileCode);
    expect(fileCodeEvent.defaultPrevented).toBe(true);
    expect(menuLabels()).toEqual(['Copy code']);

    const filePhrase = selectPhrase('Preview body', container.querySelector('.file-preview')!);
    const fileSelectedEvent = await rightClick(filePhrase);
    expect(fileSelectedEvent.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 4. ThreadChanges diff viewer: selected diff text yields to native OS menu; chrome buttons stay prevented.
    await act(async () => root.render(<ThreadChanges thread={makeThread('diff-thread')} active />));
    await act(async () => {});
    const diffCode = container.querySelector('.changes-line code')!;
    selectPhrase('fn a()', diffCode);
    expect((await rightClick(diffCode)).defaultPrevented).toBe(false);
    const diffNavButton = container.querySelector('.changes-files button')!;
    expect((await rightClick(diffNavButton)).defaultPrevented).toBe(true);
  } finally {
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

    // Suppress app chrome both without a selection AND while text is selected in chat.
    const spacer = container.querySelector('.messages-spacer')!;
    const copyMsgBtn = container.querySelector('.copy-message')!;
    for (const withSelection of [false, true]) {
      if (withSelection) selectPhrase('scheduler loop');
      else document.getSelection()?.removeAllRanges();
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

it('does not hijack native context menu on editable controls inside the transcript', async () => {
  await mountChat();
  const message = container.querySelector('.message.assistant')!;
  const inlineTextarea = document.createElement('textarea');
  inlineTextarea.value = 'Draft note';
  message.append(inlineTextarea);

  const event = await rightClick(inlineTextarea);
  expect(event.defaultPrevented).toBe(false);
  expect(document.querySelector('[role="menu"]')).toBeNull();
});
