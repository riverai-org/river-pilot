// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { EditorState } from '@codemirror/state';
import { drawSelection, EditorView } from '@codemirror/view';
import { workflow } from '../src/api';
import { ApprovalPanel } from '../src/Approval';
import { copyRichText, copyText } from '../src/clipboard';
import { installContextMenuGuard } from '../src/contextMenuGuard';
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
import { PlanPane } from '../src/PlanPane';
import { resetPlanStoreForTest } from '../src/planStore';
import { type QuoteTarget } from '../src/QuoteSelection';
import { ThreadChanges } from '../src/ThreadChanges';
import { ThreadChat } from '../src/ThreadChat';
import { ThreadReference } from '../src/ThreadReference';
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

function menuLabels(): string[] {
  return [...document.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')].map(
    (button) =>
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
  resetPlanStoreForTest();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('allows the native OS context menu on both unselected and selected chat prose, code blocks, tool command/output, and tables while keeping Copy buttons working', async () => {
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

    await act(async () => {
      const details = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.run-header')!.click();
    });

    const userPara = container.querySelector('.message.user .markdown p')!;
    const assistantPara = container.querySelector('.message.assistant .markdown p')!;
    const code = container.querySelector('.markdown-code-block pre code')!;
    const commandPre = container.querySelector('.run-command')!;
    const outputPre = container.querySelector('.run-output')!;
    const tableCell = container.querySelector('table td')!;

    // Unselected right-clicks in chat content never call preventDefault or mount a custom menu.
    document.getSelection()?.removeAllRanges();
    for (const target of [userPara, assistantPara, code, commandPre, outputPre, tableCell]) {
      const event = await rightClick(target);
      expect(event.defaultPrevented).toBe(false);
      expect(document.querySelector('[role="menu"]')).toBeNull();
    }

    // Selected right-clicks across chat content also yield cleanly to the native OS context menu.
    for (const [phrase, scope] of [
      ['scheduler loop', assistantPara],
      ['retries', code],
      ['cargo test', commandPre],
      ['12 passed', outputPre],
      ['repository', container.querySelector('table')!],
    ] as const) {
      const selectedTarget = selectPhrase(phrase, scope);
      const event = await rightClick(selectedTarget);
      expect(event.defaultPrevented).toBe(false);
      expect(document.querySelector('[role="menu"]')).toBeNull();
      expect(document.getSelection()?.toString()).toBe(phrase);
    }

    // Chrome buttons inside chat messages (Copy message, Copy code, tool summary/run header) stay suppressed.
    for (const chrome of [
      container.querySelector('.copy-message')!,
      container.querySelector('.copy-code')!,
      container.querySelector('.collapsed-updates > summary')!,
      container.querySelector('.run-header')!,
    ]) {
      expect((await rightClick(chrome)).defaultPrevented).toBe(true);
      expect(document.querySelector('[role="menu"]')).toBeNull();
    }

    // Existing Copy message and Copy code buttons still work cleanly.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.message.assistant .copy-message')!.click();
    });
    expect(copyRichText).toHaveBeenLastCalledWith(
      replyText,
      expect.stringContaining('<a href="https://docs.rs/tokio">Docs</a>'),
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('.copy-code')!.click();
    });
    expect(copyText).toHaveBeenLastCalledWith('export const retries = 3;\n');
  } finally {
    teardown();
  }
});

it('keeps LinkContextMenu on unselected, WebKit-normalized, boundary-touching, and partially-unselected links while yielding on spanning selections across all six link kinds', async () => {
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
          title: 'Remove custom content context menu',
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

  const dismissMenu = async () => {
    await act(async () => {
      document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    });
    expect(document.querySelector('[role="menu"]')).toBeNull();
  };

  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pr_preview', 'github_commits']}>
          <OpenThread value={vi.fn()}>
            <ThreadTitles value={{ 'other-thread': 'Other thread' }}>
              <ThreadDirectory value={[]}>
                <ChatMarkdown value>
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
                  <Toast />
                </ChatMarkdown>
              </ThreadDirectory>
            </ThreadTitles>
          </OpenThread>
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});

    const paragraph = container.querySelector('.message.assistant .markdown p')!;
    const fileLink = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    const webLink = container.querySelector<HTMLAnchorElement>('a.web-link')!;
    const prLink = container.querySelector<HTMLAnchorElement>('a.pr-reference')!;
    const commitLink = container.querySelector<HTMLAnchorElement>('a.commit-link')!;
    const planChip = container.querySelector<HTMLButtonElement>('button.plan-reference')!;
    const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;

    // 1. Unselected links across all six kinds open LinkContextMenu with app-specific actions.
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    expect((await rightClick(fileLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy path');
    expect(menuLabels()).toContain('Open in side panel');
    expect((await rightClick(prLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy PR URL');
    expect((await rightClick(commitLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy SHA');
    expect((await rightClick(planChip)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy reference');
    expect((await rightClick(threadChip)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy reference');
    await dismissMenu();

    // 2. Intra-link selections — including WebKit-normalized endpoints anchored on the trailing
    //    offset of the preceding text node or offset 0 of the following text node, and
    //    `selectNode(element)` — still open LinkContextMenu cleanly.
    const beforeWeb = webLink.previousSibling as Text;
    const webText = textNode('Tokio docs', webLink);
    const afterWeb = webLink.nextSibling as Text;

    // WebKit Selection.modify('extend', 'forward', 'word') style: (beforeText, end) -> (webText, 5)
    selectRange([beforeWeb, beforeWeb.data.length], [webText, 'Tokio'.length]);
    expect(document.getSelection()?.toString()).toBe('Tokio');
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    // Reverse WebKit normalization: last word ending at (afterText, 0)
    selectRange([webText, 'Tokio '.length], [afterWeb, 0]);
    expect(document.getSelection()?.toString()).toBe('docs');
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    // `selectNode(element)` on link and reference button selects no outside text
    const wholeWeb = document.createRange();
    wholeWeb.selectNode(webLink);
    document.getSelection()!.removeAllRanges();
    document.getSelection()!.addRange(wholeWeb);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    const wholeThread = document.createRange();
    wholeThread.selectNode(threadChip);
    document.getSelection()!.removeAllRanges();
    document.getSelection()!.addRange(wholeThread);
    expect((await rightClick(threadChip)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy reference');
    await dismissMenu();

    // 3. Zero-character boundary touches in both directions do NOT suppress LinkContextMenu.
    //    Selection ending at (webText, 0): selects preceding prose only, 0 chars inside link.
    selectRange([beforeWeb, 0], [webText, 0]);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    //    Selection starting at (webText, webText.length): selects following prose only, 0 chars inside link.
    selectRange([webText, webText.data.length], [afterWeb, afterWeb.data.length]);
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    // 4. Partial spanning selection with layout rects: clicking the selected portion yields to
    //    native OS menu, while clicking the unselected remainder of the link opens LinkContextMenu.
    selectRange([textNode('Check', paragraph), 0], [webText, 'Tokio'.length]);
    Range.prototype.getClientRects = () => [new DOMRect(100, 50, 40, 16)] as unknown as DOMRectList;
    try {
      expect((await rightClick(webLink, { clientX: 120, clientY: 58 })).defaultPrevented).toBe(
        false,
      );
      expect(document.querySelector('[role="menu"]')).toBeNull();

      expect((await rightClick(webLink, { clientX: 180, clientY: 58 })).defaultPrevented).toBe(
        true,
      );
      expect(menuLabels()).toContain('Copy URL');
      await dismissMenu();
    } finally {
      Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
    }

    // 5. Spanning selections yield to the native OS context menu on every spanned link kind,
    //    while unselected links outside the selection keep LinkContextMenu.
    selectRange([textNode('Check', paragraph), 0], [textNode('src/main.rs', fileLink), 11]);
    expect((await rightClick(fileLink)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect((await rightClick(webLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy URL');
    await dismissMenu();

    selectRange([textNode('PR ', paragraph), 0], [textNode('after.', paragraph), 6]);
    for (const spanned of [prLink, commitLink, planChip, threadChip]) {
      expect((await rightClick(spanned)).defaultPrevented).toBe(false);
    }
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect((await rightClick(fileLink)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy path');
  } finally {
    teardown();
  }
});

it('allows native OS context menu on unselected and selected content in CodeMirror (editable, read-only, selection layer, and Live Preview blocks) while suppressing editor chrome', async () => {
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
    // 1. Editable CodeMirror: both unselected and selected lines/text and selection backgrounds allow native menu.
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

    // 2. Read-only CodeMirror (`contenteditable="false"`): both unselected and selected lines allow native menu.
    expect(readonlyView.contentDOM.getAttribute('contenteditable')).toBe('false');
    const roLines = readonlyHost.querySelectorAll('.cm-line');
    expect((await rightClick(roLines[0])).defaultPrevented).toBe(false);
    expect((await rightClick(textNode('readonly line two', roLines[1]))).defaultPrevented).toBe(
      false,
    );
    selectPhrase('readonly line one', roLines[0]);
    expect((await rightClick(textNode('readonly line one', roLines[0]))).defaultPrevented).toBe(
      false,
    );

    // Editor gutters/panels/tooltips stay suppressed as chrome.
    const gutter = document.createElement('div');
    gutter.className = 'cm-gutters';
    readonlyView.scrollDOM.append(gutter);
    expect((await rightClick(gutter)).defaultPrevented).toBe(true);

    // 3. Nested `contenteditable="false"` Live Preview Markdown block inside editable ancestor:
    //    both unselected and selected prose allow native OS menu, while embedded buttons stay suppressed.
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

    document.getSelection()?.removeAllRanges();
    expect((await rightClick(blockPara)).defaultPrevented).toBe(false);
    expect((await rightClick(blockBtn)).defaultPrevented).toBe(true);
    selectPhrase('Rendered block', blockPara);
    expect((await rightClick(blockPara)).defaultPrevented).toBe(false);
    expect((await rightClick(blockBtn)).defaultPrevented).toBe(true);
  } finally {
    editableView.destroy();
    readonlyView.destroy();
    teardown();
  }
});

it('allows native OS context menu on unselected and selected content in FileEditor Markdown preview, PlanPane/Brief preview, and ThreadChanges diff viewer while keeping chrome suppressed', async () => {
  const teardown = installContextMenuGuard(document);
  const open: QuoteTarget = { threadId: 'shown', locked: false };
  const plan: Artifact = {
    id: 'p1',
    threadId: 'thread',
    kind: 'plan',
    title: 'Plan title',
    summary: 'Summary overview',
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
    // 1. PlanPane preview: unselected & selected prose, overview, and code blocks open native OS menu.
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
    const planCode = container.querySelector('.plan-preview .markdown-code-block pre code')!;
    const planOverview = container.querySelector('.plan-preview .plan-overview')!;
    const planPara = container.querySelector('.plan-preview .markdown p')!;
    expect((await rightClick(planCode)).defaultPrevented).toBe(false);
    expect((await rightClick(planOverview)).defaultPrevented).toBe(false);
    expect((await rightClick(planPara)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    const planPhrase = selectPhrase('scheduler fix', container.querySelector('.plan-preview')!);
    expect((await rightClick(planPhrase)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Code block copy button inside plan preview still works and suppresses browser menu.
    const planCopyCode = container.querySelector<HTMLButtonElement>('.plan-preview .copy-code')!;
    expect((await rightClick(planCopyCode)).defaultPrevented).toBe(true);
    await act(async () => planCopyCode.click());
    expect(copyText).toHaveBeenLastCalledWith('const ok = true;\n');

    // 2. Brief preview: unselected & selected text open native OS menu.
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
    const briefPara = container.querySelector('.plan-preview .markdown p')!;
    document.getSelection()?.removeAllRanges();
    expect((await rightClick(briefPara)).defaultPrevented).toBe(false);
    const briefPhrase = selectPhrase(
      'Key research finding',
      container.querySelector('.plan-preview')!,
    );
    expect((await rightClick(briefPhrase)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 3. FileEditor Markdown preview: unselected & selected prose and code blocks open native OS menu.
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
    document.getSelection()?.removeAllRanges();
    const fileCode = container.querySelector('.file-preview .markdown-code-block pre code')!;
    const filePara = container.querySelector('.file-preview .markdown p')!;
    expect((await rightClick(fileCode)).defaultPrevented).toBe(false);
    expect((await rightClick(filePara)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    const filePhrase = selectPhrase('Preview body', container.querySelector('.file-preview')!);
    expect((await rightClick(filePhrase)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // 4. ThreadChanges diff viewer: unselected & selected diff lines open native OS menu; nav/header buttons stay suppressed.
    await act(async () => root.render(<ThreadChanges thread={makeThread('diff-thread')} active />));
    await act(async () => {});
    document.getSelection()?.removeAllRanges();
    const diffCode = container.querySelector('.changes-line code')!;
    expect((await rightClick(diffCode)).defaultPrevented).toBe(false);
    selectPhrase('fn a()', diffCode);
    expect((await rightClick(diffCode)).defaultPrevented).toBe(false);
    const diffNavButton = container.querySelector('.changes-files button')!;
    const diffFileHeader = container.querySelector('.changes-file-header')!;
    expect((await rightClick(diffNavButton)).defaultPrevented).toBe(true);
    expect((await rightClick(diffFileHeader)).defaultPrevented).toBe(true);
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

it('allows native OS context menu on approval panels, inbox approval pre blocks, Needs-you details, release notes, and third-party licenses while suppressing surrounding buttons', async () => {
  const teardown = installContextMenuGuard(document);
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'third_party_notices') return 'MIT License\n\nPermission is hereby granted.';
  });
  try {
    // 1. ApprovalPanel (mounted outside `.message`): command pre/description allow native menu,
    //    while Allow/Decline action buttons stay suppressed.
    await act(async () =>
      root.render(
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
              request: {
                id: 'req-1',
                question: false,
                reason: 'shell',
              },
            },
          ]}
          fail={fail}
        />,
      ),
    );
    const approvalPre = container.querySelector('.approval-command pre')!;
    const approvalDesc = container.querySelector('.approval-description')!;
    const approvalBtn = container.querySelector('.approval-actions button')!;
    expect((await rightClick(approvalPre)).defaultPrevented).toBe(false);
    expect((await rightClick(approvalDesc)).defaultPrevented).toBe(false);
    selectPhrase('cargo test', approvalPre);
    expect((await rightClick(approvalPre)).defaultPrevented).toBe(false);
    expect((await rightClick(approvalBtn)).defaultPrevented).toBe(true);

    // 2. ThirdPartyLicenses (`role="document"` + `<pre>`): unselected & selected text allow native menu.
    await act(async () => root.render(<ThirdPartyLicenses />));
    await act(async () => {});
    const licenseDoc = container.querySelector('.third-party-notices')!;
    const licensePre = container.querySelector('.third-party-notices pre')!;
    document.getSelection()?.removeAllRanges();
    expect((await rightClick(licenseDoc)).defaultPrevented).toBe(false);
    expect((await rightClick(licensePre)).defaultPrevented).toBe(false);
    selectPhrase('MIT License', licensePre);
    expect((await rightClick(licensePre)).defaultPrevented).toBe(false);

    // 3. Inbox approval `<pre>`, Needs-you explanation/recommendation, update release notes `<pre>`,
    //    and document/plan load diagnostics (`.document-error`, `.plan-load-error`) all allow native
    //    OS menu while surrounding chrome/buttons stay suppressed.
    const extra = document.createElement('div');
    extra.innerHTML = [
      '<div class="approval-box inbox-approval"><pre>git push origin feat</pre><button type="button">Allow once</button></div>',
      '<div class="need-card"><p class="need-headline">Choose rollout</p><p class="need-why"><strong>Why:</strong> Needs confirmation</p><p class="need-recommendation"><strong>Recommended:</strong> Ship Canary</p><button type="button">Dismiss</button></div>',
      '<dialog open><pre class="update-notes">Fixed context menus</pre><button type="button">Close</button></dialog>',
      '<p class="document-error" role="alert">Could not read file: permission denied</p>',
      '<div class="plan-load-error"><p>Couldn’t load this plan: daemon offline</p><button type="button">Retry</button></div>',
    ].join('');
    document.body.append(extra);

    for (const selector of [
      '.inbox-approval pre',
      '.need-headline',
      '.need-why',
      '.need-recommendation',
      '.update-notes',
      '.document-error',
      '.plan-load-error p',
    ]) {
      const target = extra.querySelector(selector)!;
      document.getSelection()?.removeAllRanges();
      expect((await rightClick(target)).defaultPrevented).toBe(false);
      selectPhrase(target.textContent!.trim().split(/\s+/)[0], target);
      expect((await rightClick(target)).defaultPrevented).toBe(false);
    }
    for (const button of extra.querySelectorAll('button')) {
      expect((await rightClick(button)).defaultPrevented).toBe(true);
    }

    // 4. Fallback for selectable text outside `CONTENT_SURFACE` (including reference chips mounted
    //    outside `.message`/`.markdown`): unselected text stays suppressed as chrome, while
    //    right-clicking selected text yields to the native OS context menu.
    await act(async () =>
      root.render(
        <OpenThread value={vi.fn()}>
          <ThreadTitles value={{ 'other-thread': 'Other thread' }}>
            <div className="custom-panel">
              <p>
                Status note for <ThreadReference id="other-thread" /> outside allowlist.
              </p>
            </div>
          </ThreadTitles>
        </OpenThread>,
      ),
    );
    const panelPara = container.querySelector('.custom-panel p')!;
    const panelChip = container.querySelector<HTMLButtonElement>(
      '.custom-panel button.message-reference',
    )!;
    document.getSelection()?.removeAllRanges();
    expect((await rightClick(panelPara)).defaultPrevented).toBe(true);
    expect((await rightClick(panelChip)).defaultPrevented).toBe(true);
    expect(menuLabels()).toContain('Copy reference');

    await act(async () => {
      document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    });
    selectRange([textNode('Status note', panelPara), 0], [textNode('Other thread', panelChip), 12]);
    expect((await rightClick(panelPara)).defaultPrevented).toBe(false);
    expect((await rightClick(panelChip)).defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();

    // Pointer-aware fallback: clicking outside selection rects in the same non-allowlisted `<p>`
    // stays suppressed while clicking inside the selection rect opens the native OS menu.
    Range.prototype.getClientRects = () => [new DOMRect(100, 50, 80, 16)] as unknown as DOMRectList;
    try {
      expect((await rightClick(panelPara, { clientX: 120, clientY: 58 })).defaultPrevented).toBe(
        false,
      );
      expect((await rightClick(panelPara, { clientX: 20, clientY: 58 })).defaultPrevented).toBe(
        true,
      );
    } finally {
      Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
    }
  } finally {
    teardown();
  }
});

it('does not hijack native context menu on editable controls inside the transcript', async () => {
  await mountChat();
  const teardown = installContextMenuGuard(document);
  try {
    const message = container.querySelector('.message.assistant')!;
    const inlineTextarea = document.createElement('textarea');
    inlineTextarea.value = 'Draft note';
    message.append(inlineTextarea);

    const event = await rightClick(inlineTextarea);
    expect(event.defaultPrevented).toBe(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();
  } finally {
    teardown();
  }
});
