// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { backend } from '../src/api';
import { Daily } from '../src/Daily';
import { DecisionDock } from '../src/DecisionDock';
import type { EditorCommands } from '../src/editorCommands';
import FileEditor from '../src/FileEditor';
import { ThreadTitles } from '../src/hooks';
import { MessageMeta } from '../src/MessageMeta';
import { NeedsYou } from '../src/NeedsYou';
import { PlanPane } from '../src/PlanPane';
import { QuestionCard } from '../src/QuestionCard';
import {
  elementRichHtml,
  markdownToRichHtml,
  safeExternalHref,
  selectionClipboard,
} from '../src/richCopy';
import { ThreadChat } from '../src/ThreadChat';
import { Toast } from '../src/Toast';
import { createTranscriptCache } from '../src/transcripts';
import {
  defaultConfig,
  type Artifact,
  type DailyPageView,
  type Item,
  type NeedsHuman,
  type Thread,
} from '../src/types';

const nativeClipboard = vi.hoisted(() => ({
  writeText: vi.fn(async () => undefined),
  writeHtml: vi.fn(async () => undefined),
}));

vi.mock('@tauri-apps/plugin-clipboard-manager', () => nativeClipboard);
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
  workflow: vi.fn(),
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
    <div className="plan-editor-stub" contentEditable="true" suppressContentEditableWarning>
      {initialValue}
    </div>
  ),
}));

const emailDraft = [
  '## Q4 Launch Update',
  '',
  'Hi team — here is the **bold** and *italic* summary with ~~deprecated~~ notes, `inline_flag`, and the [Release Notes](https://example.com/notes).',
  '',
  '- First bullet item',
  '  1. Nested step **one**',
  '  2. Nested step two',
  '- Second bullet item with [Docs](https://docs.rs/tokio) and [Support](mailto:team@example.com)',
  '',
  'Internal refs: [main.rs](src/main.rs#L12), [@Captain](thread:cap-1), [Spec](plan:plan-1), [Bad](javascript:alert%281%29), [Page](river-pilot-page:preview), [Local](file:///etc/passwd).',
  '',
  '> Please reply inline if anything looks off.',
  '',
  '---',
  '',
  '| Field | Value |',
  '| --- | --- |',
  '| Source | `repository` |',
  '| Rate | $x^2$ |',
  '',
  '```ts',
  'export const retries = 3;',
  '```',
].join('\n');

let container: HTMLDivElement;
let root: Root;

function makeThread(id = 'thread'): Thread {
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
  };
}

function findText(text: string, within: ParentNode = container): Text {
  const walker = document.createTreeWalker(within, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode() as Text | null;
  while (node && !node.data.includes(text)) node = walker.nextNode() as Text | null;
  if (!node) throw new Error(`No text node contains "${text}"`);
  return node;
}

function selectRange(startNode: Node, startOffset: number, endNode: Node, endOffset: number) {
  const range = document.createRange();
  range.setStart(startNode, startOffset);
  range.setEnd(endNode, endOffset);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  return range;
}

function dispatchCopy(target: Element) {
  const data = new Map<string, string>();
  const event = new Event('copy', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', {
    value: {
      setData: (type: string, value: string) => data.set(type, value),
      getData: (type: string) => data.get(type) ?? '',
    },
  });
  target.dispatchEvent(event);
  return { data, prevented: event.defaultPrevented };
}

async function mountChat(items: Item[]) {
  const subject = makeThread();
  const transcripts = createTranscriptCache(async () => ({
    threadId: subject.id,
    items,
    before: null,
  }));
  await act(async () =>
    root.render(
      <ThreadTitles.Provider value={{ 'cap-1': 'Captain' }}>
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
        />
        <Toast />
      </ThreadTitles.Provider>,
    ),
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  nativeClipboard.writeText.mockReset().mockResolvedValue(undefined);
  nativeClipboard.writeHtml.mockReset().mockResolvedValue(undefined);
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
  vi.stubGlobal('CSS', { escape: (value: string) => value });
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
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

describe('rich-text copy across chat, plans, files, and message buttons', () => {
  it('writes clean semantic text/html and clean text/plain on native copy of formatted chat text', async () => {
    await mountChat([
      { id: 'email-1', threadId: 'thread', kind: 'assistant', state: 'complete', text: emailDraft },
    ]);
    await act(async () => vi.dynamicImportSettled());

    const markdown = container.querySelector('.message.assistant .markdown')!;
    const range = document.createRange();
    range.selectNodeContents(markdown);
    const selection = document.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);

    const { data, prevented } = dispatchCopy(markdown);
    expect(prevented).toBe(true);

    const html = data.get('text/html') ?? '';
    const plain = data.get('text/plain') ?? '';

    expect(html).toContain('<h2>Q4 Launch Update</h2>');
    expect(html).toContain('<strong>bold</strong>');
    expect(html).toContain('<em>italic</em>');
    expect(html).toContain('<del>deprecated</del>');
    expect(html).toContain('<code>inline_flag</code>');
    expect(html).toContain('<ul>');
    expect(html).toContain('<ol>');
    expect(html).toContain('<li>');
    expect(html).toContain(
      '<blockquote><p>Please reply inline if anything looks off.</p></blockquote>',
    );
    expect(html).toContain('<hr>');
    expect(html).toContain('<a href="https://docs.rs/tokio">Docs</a>');
    expect(html).toContain('<a href="mailto:team@example.com">Support</a>');
    expect(html).toContain('<table>');
    expect(html).toContain('<th>Field</th>');
    expect(html).toContain('<td><code>repository</code></td>');
    expect(html).toContain('<pre><code>export const retries = 3;\n</code></pre>');

    // Zero inline styles, classes, data-* attributes, UI chrome, or KaTeX annotation garbage.
    expect(html).not.toMatch(/\bstyle=/i);
    expect(html).not.toMatch(/\bclass=/i);
    expect(html).not.toMatch(/\bdata-/i);
    expect(html).not.toContain('Copy table');
    expect(html).not.toContain('Copy code');
    expect(html).not.toContain('<annotation');
    expect(html).not.toContain('<button');
    expect(html).not.toContain('<svg');

    // Internal and unsafe hrefs must never become clickable links.
    expect(html).not.toMatch(/href="[^"]*javascript:/i);
    expect(html).not.toMatch(/href="[^"]*thread:/i);
    expect(html).not.toMatch(/href="[^"]*plan:/i);
    expect(html).not.toMatch(/href="[^"]*river-pilot-page:/i);
    expect(html).not.toMatch(/href="[^"]*file:/i);
    expect(html).not.toMatch(/href="src\/main\.rs/i);
    expect(html).toContain('@Captain');
    expect(html).toContain('main.rs');

    // Plain text preserves clean table TSV and strips chrome/annotations.
    expect(plain).toContain('Field\tValue');
    expect(plain).toContain('Source\trepository');
    expect(plain).not.toContain('Copy table');
    expect(plain).not.toContain('x^2');
  });

  it('preserves enclosing semantic wrappers for partial selections inside bold, link, heading, list item, and blockquote', async () => {
    await mountChat([
      { id: 'email-1', threadId: 'thread', kind: 'assistant', state: 'complete', text: emailDraft },
    ]);

    // Partial selection inside bold
    const boldNode = findText('bold');
    selectRange(boldNode, 1, boldNode, 3);
    expect(dispatchCopy(boldNode.parentElement!).data.get('text/html')).toBe('<strong>ol</strong>');

    // Partial selection inside external link in a paragraph
    const linkNode = findText('Release Notes');
    selectRange(linkNode, 0, linkNode, 7);
    expect(dispatchCopy(linkNode.parentElement!).data.get('text/html')).toBe(
      '<a href="https://example.com/notes">Release</a>',
    );

    // Partial selection inside external link inside a list item keeps both list and link wrappers
    const listLinkNode = findText('Docs');
    selectRange(listLinkNode, 0, listLinkNode, 3);
    expect(dispatchCopy(listLinkNode.parentElement!).data.get('text/html')).toBe(
      '<ul><li><a href="https://docs.rs/tokio">Doc</a></li></ul>',
    );

    // Partial selection inside heading
    const headingNode = findText('Q4 Launch Update');
    selectRange(headingNode, 3, headingNode, 9);
    expect(dispatchCopy(headingNode.parentElement!).data.get('text/html')).toBe('<h2>Launch</h2>');

    // Partial selection inside list item
    const itemNode = findText('First bullet item');
    selectRange(itemNode, 6, itemNode, 12);
    expect(dispatchCopy(itemNode.parentElement!).data.get('text/html')).toBe(
      '<ul><li>bullet</li></ul>',
    );

    // Partial selection inside blockquote
    const quoteNode = findText('Please reply inline');
    selectRange(quoteNode, 7, quoteNode, 19);
    expect(dispatchCopy(quoteNode.parentElement!).data.get('text/html')).toBe(
      '<blockquote><p>reply inline</p></blockquote>',
    );
  });

  it('keeps copying inside a fenced code block, input, textarea, and contenteditable clean plain text', async () => {
    await mountChat([
      { id: 'email-1', threadId: 'thread', kind: 'assistant', state: 'complete', text: emailDraft },
    ]);
    await act(async () => vi.dynamicImportSettled());

    // Inside fenced code block: plain text only, no HTML
    const codeEl = container.querySelector('.markdown-code-block pre code')!;
    const startTok = findText('export', codeEl);
    const endTok = findText('retries', codeEl);
    selectRange(startTok, 0, endTok, endTok.data.indexOf('retries') + 'retries'.length);
    const codeCopy = dispatchCopy(codeEl);
    expect(codeCopy.prevented).toBe(true);
    expect(codeCopy.data.get('text/plain')).toBe('export const retries');
    expect(codeCopy.data.has('text/html')).toBe(false);

    // Inside textarea (composer): not hijacked by rich copy
    const composer = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    composer.value = 'plain input';
    composer.setSelectionRange(0, 5);
    const taCopy = dispatchCopy(composer);
    expect(taCopy.prevented).toBe(false);
    expect(taCopy.data.has('text/html')).toBe(false);

    // Inside contenteditable (e.g. CodeMirror): not hijacked by rich copy
    const messages = container.querySelector('.messages')!;
    const editable = document.createElement('div');
    editable.setAttribute('contenteditable', 'true');
    editable.textContent = 'code mirror text';
    messages.append(editable);
    selectRange(editable.firstChild!, 0, editable.firstChild!, 4);
    const cmCopy = dispatchCopy(editable);
    expect(cmCopy.prevented).toBe(false);
    expect(cmCopy.data.has('text/html')).toBe(false);
  });

  it('writes both clean semantic text/html and raw Markdown text/plain when clicking the Message Copy button', async () => {
    await mountChat([
      { id: 'email-1', threadId: 'thread', kind: 'assistant', state: 'complete', text: emailDraft },
    ]);
    await act(async () => vi.dynamicImportSettled());

    await act(async () => {
      container.querySelector<HTMLButtonElement>('.copy-message')!.click();
    });

    expect(nativeClipboard.writeHtml).toHaveBeenCalledTimes(1);
    const [html, plain] = nativeClipboard.writeHtml.mock.calls[0] as unknown as [string, string];
    expect(plain).toBe(emailDraft);
    expect(html).toContain('<h2>Q4 Launch Update</h2>');
    expect(html).toContain('<strong>bold</strong>');
    expect(html).toContain('<a href="https://docs.rs/tokio">Docs</a>');
    expect(html).not.toMatch(/\bstyle=/i);
    expect(html).not.toMatch(/\bclass=/i);
    expect(html).not.toMatch(/href="[^"]*javascript:/i);
    expect(html).not.toMatch(/href="[^"]*thread:/i);
    expect(html).not.toMatch(/href="[^"]*plan:/i);
    expect(html).not.toMatch(/href="[^"]*river-pilot-page:/i);
    expect(html).not.toMatch(/href="[^"]*file:/i);
  });

  it('writes clean semantic text/html on native copy in rendered Plan preview and Markdown file preview', async () => {
    const plan: Artifact = {
      id: 'plan-1',
      threadId: 'thread',
      kind: 'brief',
      title: 'Brief',
      summary: 'Brief summary',
      text: '## Brief Heading\n\nShip **clean** [links](https://example.com) cleanly.',
      state: 'active',
      revision: 1,
      todos: [],
      at: '2026-12-03T00:00:00Z',
    };
    const subject = makeThread();
    await act(async () =>
      root.render(
        <PlanPane
          plan={plan}
          thread={subject}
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
    await act(async () => vi.dynamicImportSettled());

    const planMarkdown = container.querySelector('.plan-preview .markdown')!;
    const planRange = document.createRange();
    planRange.selectNodeContents(planMarkdown);
    const selection = document.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(planRange);

    const planCopy = dispatchCopy(planMarkdown);
    expect(planCopy.prevented).toBe(true);
    expect(planCopy.data.get('text/html')).toContain('<h2>Brief Heading</h2>');
    expect(planCopy.data.get('text/html')).toContain('<strong>clean</strong>');
    expect(planCopy.data.get('text/html')).toContain('<a href="https://example.com/">links</a>');
    expect(planCopy.data.get('text/html')).not.toMatch(/\bclass=|\bstyle=/i);

    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'watch_document')
        return {
          path: 'notes.md',
          content: '# File Heading\n\nRendered *file* with [Guide](https://example.com/guide).\n',
          hash: 'h1',
        };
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
        />,
      ),
    );
    await act(async () => vi.dynamicImportSettled());

    const fileMarkdown = container.querySelector('.file-preview .markdown')!;
    const fileRange = document.createRange();
    fileRange.selectNodeContents(fileMarkdown);
    selection.removeAllRanges();
    selection.addRange(fileRange);

    const fileCopy = dispatchCopy(fileMarkdown);
    expect(fileCopy.prevented).toBe(true);
    expect(fileCopy.data.get('text/html')).toContain('<h1>File Heading</h1>');
    expect(fileCopy.data.get('text/html')).toContain('<em>file</em>');
    expect(fileCopy.data.get('text/html')).toContain(
      '<a href="https://example.com/guide">Guide</a>',
    );
    expect(fileCopy.data.get('text/html')).not.toMatch(/\bclass=|\bstyle=/i);
  });

  it('strips UI chrome when selecting across multiple messages and preserves ordered list start numbering', async () => {
    await mountChat([
      {
        id: 'm1',
        threadId: 'thread',
        kind: 'user',
        state: 'complete',
        text: 'Please draft the **announcement**.',
        at: '2026-12-03T18:00:00Z',
      },
      {
        id: 'm2',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: [
          '1. First item',
          '2. Second **item**',
          '3. Third item',
          '',
          '- [x] Completed check',
          '- [ ] Open check',
        ].join('\n'),
        at: '2026-12-03T18:01:00Z',
      },
    ]);

    // Partial selection inside ordered list starting at item 2 preserves start="2".
    const second = findText('Second ');
    const third = findText('Third item');
    selectRange(second, 0, third, third.data.length);
    const olCopy = dispatchCopy(second.parentElement!);
    expect(olCopy.data.get('text/html')).toBe(
      '<ol start="2"><li>Second <strong>item</strong></li><li>Third item</li></ol>',
    );

    // Selecting across both messages strips message-meta, labels, timestamps, and buttons.
    const start = findText('Please draft');
    const end = findText('Open check');
    selectRange(start, 0, end, end.data.length);
    const multiCopy = dispatchCopy(container.querySelector('.messages')!);
    const html = multiCopy.data.get('text/html') ?? '';
    expect(html).toContain('<strong>announcement</strong>');
    expect(html).toContain('<ol><li>First item</li>');
    expect(html).toContain('<li>☑ Completed check</li>');
    expect(html).toContain('<li>☐ Open check</li>');
    expect(html).not.toContain('<button');
    expect(html).not.toContain('<svg');
    expect(html).not.toContain('USER');
    expect(html).not.toMatch(/\bclass=|\bstyle=|\bdata-/i);
  });

  it('keeps Copy code pure text/plain while custom ContentContextMenu Copy and Copy message write text/html + text/plain', async () => {
    await mountChat([
      { id: 'email-1', threadId: 'thread', kind: 'assistant', state: 'complete', text: emailDraft },
    ]);
    await act(async () => vi.dynamicImportSettled());

    // Copy code button must stay pure plain text (writeText, never writeHtml).
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.copy-code')!.click();
    });
    expect(nativeClipboard.writeText).toHaveBeenCalledExactlyOnceWith(
      'export const retries = 3;\n',
    );
    expect(nativeClipboard.writeHtml).not.toHaveBeenCalled();

    // Right-clicking selected formatted text opens ContentContextMenu and Copy writes clean semantic HTML + plain text.
    const bold = findText('bold');
    selectRange(bold, 0, bold, bold.data.length);
    let selectedMenuEvent!: MouseEvent;
    await act(async () => {
      selectedMenuEvent = new MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        clientX: 80,
        clientY: 60,
      });
      bold.parentElement!.dispatchEvent(selectedMenuEvent);
    });
    expect(selectedMenuEvent.defaultPrevented).toBe(true);
    const copySelButton = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]'),
    ].find((btn) => btn.textContent?.startsWith('Copy'))!;
    expect(copySelButton).toBeTruthy();
    await act(async () => {
      copySelButton.click();
    });
    expect(nativeClipboard.writeHtml).toHaveBeenCalledTimes(1);
    expect(nativeClipboard.writeHtml).toHaveBeenLastCalledWith('<strong>bold</strong>', 'bold');

    // Keyboard Cmd+C / DOM copy handler also keeps writing clean semantic HTML + plain text.
    const nativeCopy = dispatchCopy(bold.parentElement!);
    expect(nativeCopy.prevented).toBe(true);
    expect(nativeCopy.data.get('text/html')).toBe('<strong>bold</strong>');
    expect(nativeCopy.data.get('text/plain')).toBe('bold');

    // Right-clicking unselected prose opens Copy message and writes both clean HTML and raw Markdown.
    document.getSelection()?.removeAllRanges();
    let unselectedMenuEvent!: MouseEvent;
    await act(async () => {
      unselectedMenuEvent = new MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        clientX: 80,
        clientY: 60,
      });
      bold.parentElement!.dispatchEvent(unselectedMenuEvent);
    });
    expect(unselectedMenuEvent.defaultPrevented).toBe(true);
    const copyMessageButton = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]'),
    ].find((btn) => btn.textContent?.includes('Copy message'))!;
    expect(copyMessageButton).toBeTruthy();
    await act(async () => {
      copyMessageButton.click();
    });
    expect(nativeClipboard.writeHtml).toHaveBeenCalledTimes(2);
    const [msgHtml, msgPlain] = nativeClipboard.writeHtml.mock.calls[1] as unknown as [
      string,
      string,
    ];
    expect(msgPlain).toBe(emailDraft);
    expect(msgHtml).toContain('<h2>Q4 Launch Update</h2>');
    expect(msgHtml).toContain('<strong>bold</strong>');

    // The message meta Copy button also writes both clean HTML and raw Markdown.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.copy-message')!.click();
    });
    expect(nativeClipboard.writeHtml).toHaveBeenCalledTimes(3);
    const [btnHtml, btnPlain] = nativeClipboard.writeHtml.mock.calls[2] as unknown as [
      string,
      string,
    ];
    expect(btnPlain).toBe(emailDraft);
    expect(btnHtml).toContain('<h2>Q4 Launch Update</h2>');
    expect(btnHtml).toContain('<strong>bold</strong>');
  });

  it('handles standalone MessageMeta fallback and rejects unsafe tags, attributes, and schemes', async () => {
    const unsafeMd = [
      'Hello **world** <script>alert(1)</script>',
      '',
      '[Good](https://example.com/a?x=1&y=2)',
      '[Mail](mailto:user@example.com)',
      '[XSS](javascript:alert(1))',
      '[Data](data:text/html,<script>alert(1)</script>)',
      '[File](file:///etc/passwd)',
      '[Thread](thread:abc)',
      '[Plan](plan:def)',
      '[Page](river-pilot-page:123)',
      '[App](river-pilot://open)',
    ].join('\n');

    await act(async () =>
      root.render(
        <MessageMeta
          item={{
            id: 'standalone',
            threadId: 'thread',
            kind: 'assistant',
            state: 'complete',
            text: unsafeMd,
          }}
          fail={vi.fn()}
        />,
      ),
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.copy-message')!.click();
    });
    expect(nativeClipboard.writeHtml).toHaveBeenCalledTimes(1);
    const [html, plain] = nativeClipboard.writeHtml.mock.calls[0] as unknown as [string, string];
    expect(plain).toBe(unsafeMd);
    expect(html).toContain('<strong>world</strong>');
    expect(html).toContain('&lt;script&gt;alert(1)&lt;/script&gt;');
    expect(html).not.toContain('<script');
    expect(html).toContain('<a href="https://example.com/a?x=1&amp;y=2">Good</a>');
    expect(html).toContain('<a href="mailto:user@example.com">Mail</a>');
    expect(html).not.toMatch(
      /href="[^"]*(?:javascript:|data:|file:|thread:|plan:|river-pilot-page:|river-pilot:)/i,
    );

    // Direct security checks on helpers
    expect(safeExternalHref('https://example.com/path')).toBe('https://example.com/path');
    expect(safeExternalHref('http://example.com')).toBe('http://example.com/');
    expect(safeExternalHref('mailto:a@example.com')).toBe('mailto:a@example.com');
    expect(safeExternalHref('javascript:alert(1)')).toBeUndefined();
    expect(safeExternalHref('JavaScript:alert(1)')).toBeUndefined();
    expect(safeExternalHref('https://example.com/\nfoo')).toBeUndefined();
    expect(safeExternalHref('vbscript:msgbox(1)')).toBeUndefined();
    expect(safeExternalHref('data:text/html,hi')).toBeUndefined();
    expect(safeExternalHref('file:///etc/passwd')).toBeUndefined();
    expect(safeExternalHref('thread:123')).toBeUndefined();
    expect(safeExternalHref('plan:123')).toBeUndefined();
    expect(safeExternalHref('river-pilot-page:abc')).toBeUndefined();
    expect(safeExternalHref('src/main.rs#L1')).toBeUndefined();

    // DOM sanitizer strips inline styles, event handlers, scripts, and dark-mode colors.
    const hostile = document.createElement('div');
    hostile.innerHTML =
      '<p style="background-color:#111;color:#fff" onclick="evil()" class="dark">' +
      '<b style="color:red">Bold</b> <a href="javascript:alert(1)" onclick="x()">Bad</a> ' +
      '<a href="https://example.com/ok" style="color:blue">Good</a><script>boom()</script></p>';
    expect(elementRichHtml(hostile)).toBe(
      '<p><strong>Bold</strong> Bad <a href="https://example.com/ok">Good</a></p>',
    );

    // Single unformatted plain paragraph returns undefined (plain-text only).
    expect(markdownToRichHtml('Plain single line')).toBeUndefined();
    // Multi-paragraph plain prose preserves paragraph structure.
    expect(markdownToRichHtml('Hi team,\n\nThanks!')).toBe('<p>Hi team,</p><p>Thanks!</p>');
  });

  it('preserves ordered-list ordinals on cross-paragraph, nested-list, and zero-start selections', () => {
    // 1. Cross-paragraph selection starting at item 2 of <ol start="5"> emits start="6".
    const host = document.createElement('div');
    host.className = 'markdown';
    host.innerHTML = '<ol start="5"><li>Five</li><li>Six</li></ol><p>After paragraph</p>';
    document.body.append(host);

    const six = findText('Six', host);
    const after = findText('After paragraph', host);
    selectRange(six, 0, after, after.data.length);
    expect(selectionClipboard(host)?.html).toBe(
      '<ol start="6"><li>Six</li></ol><p>After paragraph</p>',
    );

    // 2. Nested <ol start="8"> inside outer <ol start="1"> keeps outer ordinal intact and updates inner to 9.
    host.innerHTML =
      '<ol><li>Outer 1<ol start="8"><li>Inner 8</li><li>Inner 9</li></ol></li><li>Outer 2</li></ol><p>Tail</p>';
    const inner9 = findText('Inner 9', host);
    const outer2 = findText('Outer 2', host);
    selectRange(inner9, 0, outer2, outer2.data.length);
    expect(selectionClipboard(host)?.html).toBe(
      '<ol><li><ol start="9"><li>Inner 9</li></ol></li><li>Outer 2</li></ol>',
    );

    const tail = findText('Tail', host);
    selectRange(inner9, 0, tail, tail.data.length);
    expect(selectionClipboard(host)?.html).toBe(
      '<ol><li><ol start="9"><li>Inner 9</li></ol></li><li>Outer 2</li></ol><p>Tail</p>',
    );

    // 3. Zero-started ordered list keeps start="0" in DOM selection, DOM element, and HAST Markdown paths.
    host.innerHTML = '<ol start="0"><li>Zero</li><li>One</li></ol>';
    expect(elementRichHtml(host)).toBe('<ol start="0"><li>Zero</li><li>One</li></ol>');
    const zero = findText('Zero', host);
    selectRange(zero, 0, zero, zero.data.length);
    expect(selectionClipboard(host)?.html).toBe('<ol start="0"><li>Zero</li></ol>');
    expect(markdownToRichHtml('0. Zero\n1. One')).toBe(
      '<ol start="0"><li>Zero</li><li>One</li></ol>',
    );
  });

  it('preserves consecutive blank lines inside preformatted code blocks during mixed prose/code copies', () => {
    const host = document.createElement('div');
    host.className = 'markdown';
    host.innerHTML =
      '<p>Before</p>' +
      '<div class="markdown-code-block">' +
      '<pre><code>first\n\n\nlast\n</code></pre>' +
      '<button class="copy-code" type="button">Copy code</button>' +
      '</div>' +
      '<p>After</p>';
    document.body.append(host);

    const before = findText('Before', host);
    const after = findText('After', host);
    selectRange(before, 0, after, after.data.length);
    const copied = selectionClipboard(host);
    expect(copied?.plain).toBe('Before\n\nfirst\n\n\nlast\n\nAfter');
    expect(copied?.html).toBe('<p>Before</p><pre><code>first\n\n\nlast\n</code></pre><p>After</p>');
  });

  it('skips nonempty table cells touched only at text-node endpoints while keeping genuinely empty cells', () => {
    const host = document.createElement('div');
    host.className = 'markdown';
    host.innerHTML = '<table><tbody><tr><td>a</td><td>b</td><td>c</td></tr></tbody></table>';
    document.body.append(host);

    const a = findText('a', host);
    const c = findText('c', host);

    // Start at end of "a" (offset 1) through end of "c": must not emit phantom empty first column.
    selectRange(a, 1, c, 1);
    const fromEnd = selectionClipboard(host);
    expect(fromEnd?.plain).toBe('b\tc');
    expect(fromEnd?.html).toBe('<table><tbody><tr><td>b</td><td>c</td></tr></tbody></table>');

    // Start at "a" (offset 0) through start of "c" (offset 0): must not emit phantom empty last column.
    selectRange(a, 0, c, 0);
    const toStart = selectionClipboard(host);
    expect(toStart?.plain).toBe('a\tb');
    expect(toStart?.html).toBe('<table><tbody><tr><td>a</td><td>b</td></tr></tbody></table>');

    // Genuinely empty middle cell remains preserved.
    host.innerHTML = '<table><tbody><tr><td>a</td><td></td><td>c</td></tr></tbody></table>';
    const a2 = findText('a', host);
    const c2 = findText('c', host);
    selectRange(a2, 0, c2, 1);
    const withEmpty = selectionClipboard(host);
    expect(withEmpty?.plain).toBe('a\t\tc');
    expect(withEmpty?.html).toBe(
      '<table><tbody><tr><td>a</td><td></td><td>c</td></tr></tbody></table>',
    );
  });

  it('keeps loose Markdown ordered-list numbering and clips mixed prose/table boundary cells cleanly', async () => {
    // 1. Loose Markdown list rendered through ThreadChat/Markdown: grazing end of item 5 must number item 6 as 6.
    await mountChat([
      {
        id: 'loose-ol',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: '5. Five\n\n6. Six\n\nAfter paragraph',
      },
    ]);
    const five = findText('Five');
    const after = findText('After paragraph');
    selectRange(five, five.data.length, after, after.data.length);
    const looseCopy = dispatchCopy(container.querySelector('.messages')!);
    expect(looseCopy.data.get('text/html')).toContain('<ol start="6">');
    expect(looseCopy.data.get('text/html')).not.toContain('Five');
    expect(looseCopy.data.get('text/html')).toContain('Six');

    // 2. Mixed table -> prose starting at text-node endpoint of "a": no leading phantom column.
    const host = document.createElement('div');
    host.className = 'markdown';
    host.innerHTML =
      '<p>before</p><table><tbody><tr><td>a</td><td>b</td><td>c</td></tr></tbody></table><p>after</p>';
    document.body.append(host);

    const a = findText('a', host);
    const afterP = findText('after', host);
    selectRange(a, 1, afterP, afterP.data.length);
    const tableToProse = selectionClipboard(host);
    expect(tableToProse?.plain).toBe('b\tc\n\nafter');
    expect(tableToProse?.html).toBe(
      '<table><tbody><tr><td>b</td><td>c</td></tr></tbody></table><p>after</p>',
    );

    // 3. Mixed prose -> table ending at offset 0 of "c": no trailing phantom column.
    const beforeP = findText('before', host);
    const c = findText('c', host);
    selectRange(beforeP, 0, c, 0);
    const proseToTable = selectionClipboard(host);
    expect(proseToTable?.plain).toBe('before\n\na\tb');
    expect(proseToTable?.html).toBe(
      '<p>before</p><table><tbody><tr><td>a</td><td>b</td></tr></tbody></table>',
    );

    // 4. Mixed prose -> table with genuinely empty interior cell preserves the empty cell.
    host.innerHTML =
      '<p>before</p><table><tbody><tr><td>a</td><td></td><td>c</td></tr></tbody></table><p>after</p>';
    const before2 = findText('before', host);
    const after2 = findText('after', host);
    selectRange(before2, 0, after2, after2.data.length);
    const withEmpty = selectionClipboard(host);
    expect(withEmpty?.plain).toBe('before\n\na\t\tc\n\nafter');
    expect(withEmpty?.html).toBe(
      '<p>before</p><table><tbody><tr><td>a</td><td></td><td>c</td></tr></tbody></table><p>after</p>',
    );
  });

  it('preserves roots and grouped fractions in both HTML and plain text for prose and table cells', async () => {
    const formulaMessage = [
      '**Result**: $\\sqrt{x}$, $\\sqrt{x+1}$, $\\sqrt[3]{x+1}$, $\\frac{1}{2}$, $\\frac{a+b}{c+d}$, $\\frac{(a)+(b)}{2}$, $\\sqrt{\\frac{a+b}{c}}$, $2^{\\sqrt{x}}$, ${\\frac{a}{b}}^2$, ${\\frac{a+b}{c+d}}^2$, and ${\\sqrt{x}}^2$.',
      '',
      '| Formula | Value |',
      '| --- | --- |',
      '| Root | $\\sqrt{x+1}$ |',
      '| Ratio | $\\frac{a+b}{c+d}$ |',
    ].join('\n');

    await mountChat([
      {
        id: 'math-1',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: formulaMessage,
      },
    ]);
    await act(async () => vi.dynamicImportSettled());

    // 1. Formatted paragraph selection preserves radicals and fraction grouping in HTML and plain text.
    const paragraph = container.querySelector('.message.assistant .markdown p')!;
    const range = document.createRange();
    range.selectNodeContents(paragraph);
    const selection = document.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);

    const paraCopy = dispatchCopy(paragraph);
    expect(paraCopy.prevented).toBe(true);
    expect(paraCopy.data.get('text/html')).toBe(
      '<strong>Result</strong>: √x, √(x+1), <sup>3</sup>√(x+1), 1/2, (a+b)/(c+d), ((a)+(b))/2, √((a+b)/c), 2<sup>√x</sup>, (a/b)<sup>2</sup>, ((a+b)/(c+d))<sup>2</sup>, and (√x)<sup>2</sup>.',
    );
    expect(paraCopy.data.get('text/plain')).toBe(
      'Result: √x, √(x+1), root(3, x+1), 1/2, (a+b)/(c+d), ((a)+(b))/2, √((a+b)/c), 2√x, (a/b)2, ((a+b)/(c+d))2, and (√x)2.',
    );

    // 2. Multi-cell table selection preserves radicals and grouped fractions in TSV and HTML.
    const table = container.querySelector('.message.assistant .markdown table')!;
    const rootLabel = findText('Root', table);
    const ratioCell = table.querySelectorAll('tbody tr')[1].querySelectorAll('td')[1];
    selectRange(rootLabel, 0, ratioCell, ratioCell.childNodes.length);
    const tableCopy = dispatchCopy(table);
    expect(tableCopy.prevented).toBe(true);
    expect(tableCopy.data.get('text/plain')).toBe('Root\t√(x+1)\nRatio\t(a+b)/(c+d)');
    expect(tableCopy.data.get('text/html')).toBe(
      '<table><tbody><tr><td>Root</td><td>√(x+1)</td></tr><tr><td>Ratio</td><td>(a+b)/(c+d)</td></tr></tbody></table>',
    );

    // 3. Message Copy button preserves the exact same formula semantics in HTML.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.copy-message')!.click();
    });
    expect(nativeClipboard.writeHtml).toHaveBeenCalledTimes(1);
    const [msgHtml, msgPlain] = nativeClipboard.writeHtml.mock.calls[0] as unknown as [
      string,
      string,
    ];
    expect(msgPlain).toBe(formulaMessage);
    expect(msgHtml).toContain(
      '<p><strong>Result</strong>: √x, √(x+1), <sup>3</sup>√(x+1), 1/2, (a+b)/(c+d), ((a)+(b))/2, √((a+b)/c), 2<sup>√x</sup>, (a/b)<sup>2</sup>, ((a+b)/(c+d))<sup>2</sup>, and (√x)<sup>2</sup>.</p>',
    );
    expect(msgHtml).toContain('<td>√(x+1)</td>');
    expect(msgHtml).toContain('<td>(a+b)/(c+d)</td>');
  });

  it('preserves MathML structure when selection endpoints fall inside rendered formulas', async () => {
    const formulaMessage = [
      'Simple $\\frac{1}{2}$, compound $\\frac{a+b}{c+d}$, power $x^2$, frac power ${\\frac{a+b}{c+d}}^2$, root $\\sqrt{x+1}$, nth $\\sqrt[3]{y+1}$, and scripts $z_{i+1}^{n-1}$ tail.',
      '',
      '| Label | Expr |',
      '| --- | --- |',
      '| One | $\\frac{a+b}{c+d}$ |',
      '| Two | $x^2$ |',
    ].join('\n');

    await mountChat([
      {
        id: 'math-endpoints',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: formulaMessage,
      },
    ]);
    await act(async () => vi.dynamicImportSettled());

    const maths = [...container.querySelectorAll('.message.assistant .markdown p math')];
    expect(maths).toHaveLength(7);

    // 1. Simple fraction: endpoints inside numerator "1" and denominator "2" (commonAncestor = <mfrac>).
    const [simpleFrac, compoundFrac, powerMath, fracPowerMath, sqrtMath, mrootMath, msubsupMath] =
      maths;
    const num1 = findText('1', simpleFrac);
    const den2 = findText('2', simpleFrac);
    selectRange(num1, 0, den2, 1);
    const simpleCopy = dispatchCopy(simpleFrac);
    expect(simpleCopy.prevented).toBe(true);
    expect(simpleCopy.data.get('text/plain')).toBe('1/2');
    expect(simpleCopy.data.has('text/html')).toBe(false);

    // 2. Compound fraction: endpoints inside "a" and "d" keep grouping and slash.
    const aNode = findText('a', compoundFrac);
    const dNode = findText('d', compoundFrac);
    selectRange(aNode, 0, dNode, 1);
    const compoundCopy = dispatchCopy(compoundFrac);
    expect(compoundCopy.prevented).toBe(true);
    expect(compoundCopy.data.get('text/plain')).toBe('(a+b)/(c+d)');

    // 3. Superscript: endpoints inside base "x" and exponent "2" keep <sup>.
    const xNode = findText('x', powerMath);
    const exp2 = findText('2', powerMath);
    selectRange(xNode, 0, exp2, 1);
    const powerCopy = dispatchCopy(powerMath);
    expect(powerCopy.prevented).toBe(true);
    expect(powerCopy.data.get('text/plain')).toBe('x2');
    expect(powerCopy.data.get('text/html')).toBe('x<sup>2</sup>');

    // Selecting ONLY the base "x" inside x^2 stays plain "x", while ONLY "2" keeps <sup>2</sup>.
    selectRange(xNode, 0, xNode, 1);
    const baseOnly = dispatchCopy(powerMath);
    expect(baseOnly.data.get('text/plain')).toBe('x');
    expect(baseOnly.data.has('text/html')).toBe(false);
    selectRange(exp2, 0, exp2, 1);
    const expOnly = dispatchCopy(powerMath);
    expect(expOnly.data.get('text/plain')).toBe('2');
    expect(expOnly.data.get('text/html')).toBe('<sup>2</sup>');

    // 4. Fraction raised to a power: endpoints inside "a" and exponent "2" preserve ((a+b)/(c+d))^2.
    const fpA = findText('a', fracPowerMath);
    const fp2 = findText('2', fracPowerMath);
    selectRange(fpA, 0, fp2, 1);
    const fpCopy = dispatchCopy(fracPowerMath);
    expect(fpCopy.data.get('text/plain')).toBe('((a+b)/(c+d))2');
    expect(fpCopy.data.get('text/html')).toBe('((a+b)/(c+d))<sup>2</sup>');

    // 5. Square root: full radicand selection keeps √(x+1), partial substring unwraps to "x".
    const rx = findText('x', sqrtMath);
    const r1 = findText('1', sqrtMath);
    selectRange(rx, 0, r1, 1);
    expect(dispatchCopy(sqrtMath).data.get('text/plain')).toBe('√(x+1)');
    selectRange(rx, 0, rx, 1);
    expect(dispatchCopy(sqrtMath).data.get('text/plain')).toBe('x');

    // 6. nth root: selecting across radicand and index keeps <sup>3</sup>√(y+1) and root(3, y+1).
    const my = findText('y', mrootMath);
    const m3 = findText('3', mrootMath);
    selectRange(my, 0, m3, 1);
    const mrootCopy = dispatchCopy(mrootMath);
    expect(mrootCopy.data.get('text/plain')).toBe('root(3, y+1)');
    expect(mrootCopy.data.get('text/html')).toBe('<sup>3</sup>√(y+1)');

    // 7. Combined sub/superscript: full selection keeps both; base+sub keeps <sub> only.
    const zNode = findText('z', msubsupMath);
    const sub1 = findText('1', msubsupMath.querySelector('msubsup')!.children[1]);
    const sup1 = findText('1', msubsupMath.querySelector('msubsup')!.children[2]);
    selectRange(zNode, 0, sup1, 1);
    expect(dispatchCopy(msubsupMath).data.get('text/html')).toBe('z<sub>i+1</sub><sup>n−1</sup>');
    selectRange(zNode, 0, sub1, 1);
    expect(dispatchCopy(msubsupMath).data.get('text/html')).toBe('z<sub>i+1</sub>');

    // 8. Mixed prose + formula boundaries: grazing offset 0 of denominator does not emit dangling '/'.
    const simpleWord = findText('Simple ');
    const cNode = findText('c', compoundFrac);
    selectRange(simpleWord, 0, cNode, 0);
    const grazedCopy = dispatchCopy(simpleWord.parentElement!);
    expect(grazedCopy.data.get('text/plain')).toBe('Simple 1/2, compound a+b');

    // Formula -> prose starting inside denominator emits denominator cleanly followed by prose.
    const tailWord = findText(' tail.');
    selectRange(cNode, 0, tailWord, tailWord.data.length);
    const toProse = dispatchCopy(tailWord.parentElement!);
    expect(toProse.data.get('text/plain')).toContain('c+d, power x2');
    expect(toProse.data.get('text/html')).toContain('c+d, power x<sup>2</sup>');

    // 9. Multi-cell table selection starting inside a fraction denominator and ending inside x^2.
    const table = container.querySelector('.message.assistant .markdown table')!;
    const tableMaths = [...table.querySelectorAll('math')];
    const tableC = findText('c', tableMaths[0]);
    const table2 = findText('2', tableMaths[1]);
    selectRange(tableC, 0, table2, 1);
    const tableCopy = dispatchCopy(table);
    expect(tableCopy.data.get('text/plain')).toBe('c+d\nTwo\tx2');
    expect(tableCopy.data.get('text/html')).toBe(
      '<table><tbody><tr><td>c+d</td></tr><tr><td>Two</td><td>x<sup>2</sup></td></tr></tbody></table>',
    );
  });

  it('wraps copied Daily results in an ordered list preserving start numbering while leaving the note input alone', async () => {
    const pageView: DailyPageView = {
      page: {
        id: 'page-1',
        block: 'block-1',
        date: '2026-12-03',
        title: 'Release notes',
        body: 'Overview with **bold** intro.',
        author: 'user',
        createdAt: '2026-12-03T10:00:00Z',
        updatedAt: '2026-12-03T10:05:00Z',
        revision: 1,
        unread: false,
        results: [
          {
            at: '2026-12-03T10:01:00Z',
            author: 'user',
            text: 'First result item',
          },
          {
            at: '2026-12-03T10:02:00Z',
            author: 'user',
            text: 'Second **result** item',
          },
        ],
      },
      files: [],
    };
    vi.mocked(backend).mockImplementation(async (name, params) => {
      if (name === 'daily') {
        if ((params as { page?: string } | undefined)?.page === 'page-1') {
          return pageView;
        }
        return {
          date: '2026-12-03',
          today: '2026-12-03',
          blocks: [],
          pages: [],
          unread: 0,
          unreadDates: [],
        };
      }
      return { docs: [], skills: [], invalidSkills: [] };
    });

    await act(async () =>
      root.render(
        <Daily
          focus={{ date: '2026-12-03', page: 'page-1' }}
          threads={[makeThread()]}
          warps={[]}
          filesOf={() => ({ cwd: '/repo', host: null, openDocument: vi.fn() })}
          select={vi.fn()}
          fail={vi.fn()}
        />,
      ),
    );
    await act(async () => Promise.resolve());

    const resultsList = container.querySelector('.daily-results')!;
    const secondText = findText('Second ', resultsList);
    const itemText = findText(' item', resultsList.querySelectorAll('li')[1]);
    selectRange(secondText, 0, itemText, itemText.data.length);

    const copyResult = dispatchCopy(secondText.parentElement!);
    expect(copyResult.prevented).toBe(true);
    expect(copyResult.data.get('text/plain')).toBe('Second result item');
    expect(copyResult.data.get('text/html')).toBe(
      '<ol start="2"><li>Second <strong>result</strong> item</li></ol>',
    );

    const noteInput = container.querySelector<HTMLInputElement>('input[aria-label="Add a note"]')!;
    noteInput.value = 'draft note';
    noteInput.setSelectionRange(0, 5);
    const inputCopy = dispatchCopy(noteInput);
    expect(inputCopy.prevented).toBe(false);
    expect(inputCopy.data.has('text/html')).toBe(false);
  });

  it('copies formatted question prompts cleanly through NeedsYou, DecisionDock, and answered QuestionCard while keeping editable answers native', async () => {
    const questionItem: Item = {
      id: 'q-1',
      threadId: 'thread',
      kind: 'question',
      state: 'pending',
      text: 'Deploy canary?',
      request: {
        id: 'q-1',
        question: true,
        blocking: true,
        questions: [
          {
            id: 'q-1a',
            question: 'Deploy **canary** per [runbook](https://example.com/runbook)?',
            options: ['Yes', 'No'],
          },
        ],
      },
    };
    const need: NeedsHuman = {
      id: 'need-1',
      kind: 'decision',
      dismissed: false,
      version: 'v1',
      title: 'Deploy canary?',
      url: 'thread:thread',
      threadId: 'thread',
      threadTitle: 'Thread',
      since: '2026-12-03T12:00:00Z',
      context: 'Context **summary**.',
      question: questionItem,
    };

    // 1. NeedsYou question prompt copies clean semantic HTML; its textarea stays native.
    await act(async () =>
      root.render(
        <NeedsYou
          needs={[need]}
          threads={[makeThread()]}
          warps={[]}
          selectedThreadId="board"
          openThread={vi.fn()}
          filesOf={() => ({ cwd: '/repo', host: null, openDocument: vi.fn() })}
          fail={vi.fn()}
        />,
      ),
    );

    const needsPrompt = container.querySelector('.need-question .question-prompt')!;
    const needsRange = document.createRange();
    needsRange.selectNodeContents(needsPrompt);
    const selection = document.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(needsRange);

    const needsCopy = dispatchCopy(needsPrompt);
    expect(needsCopy.prevented).toBe(true);
    expect(needsCopy.data.get('text/html')).toBe(
      '<p>Deploy <strong>canary</strong> per <a href="https://example.com/runbook">runbook</a>?</p>',
    );
    expect(needsCopy.data.get('text/html')).not.toMatch(/\bclass=|\bstyle=/i);

    const needsTextarea = container.querySelector<HTMLTextAreaElement>('.need-question textarea')!;
    needsTextarea.value = 'free-text answer';
    needsTextarea.setSelectionRange(0, 9);
    const needsInputCopy = dispatchCopy(needsTextarea);
    expect(needsInputCopy.prevented).toBe(false);
    expect(needsInputCopy.data.has('text/html')).toBe(false);

    // 2. DecisionDock question prompt copies clean semantic HTML; its textarea stays native.
    await act(async () =>
      root.render(
        <DecisionDock
          threadId="thread"
          decisions={[{ item: questionItem, need }]}
          fail={vi.fn()}
        />,
      ),
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.dock-heading')!.click();
    });

    const dockPrompt = container.querySelector('.dock-form .question-prompt')!;
    const dockRange = document.createRange();
    dockRange.selectNodeContents(dockPrompt);
    selection.removeAllRanges();
    selection.addRange(dockRange);

    const dockCopy = dispatchCopy(dockPrompt);
    expect(dockCopy.prevented).toBe(true);
    expect(dockCopy.data.get('text/html')).toBe(
      '<p>Deploy <strong>canary</strong> per <a href="https://example.com/runbook">runbook</a>?</p>',
    );

    const dockTextarea = container.querySelector<HTMLTextAreaElement>('.dock-form textarea')!;
    dockTextarea.value = 'dock answer';
    dockTextarea.setSelectionRange(0, 4);
    const dockInputCopy = dispatchCopy(dockTextarea);
    expect(dockInputCopy.prevented).toBe(false);
    expect(dockInputCopy.data.has('text/html')).toBe(false);

    // 3. Answered QuestionCard question text copies clean semantic HTML.
    const answeredItem: Item = {
      ...questionItem,
      state: 'complete',
      request: {
        ...questionItem.request!,
        questions: [
          {
            ...questionItem.request!.questions![0],
            answer: { selected: ['Yes'], text: '' },
          },
        ],
      },
    };
    await act(async () => root.render(<QuestionCard item={answeredItem} fail={vi.fn()} />));

    const answeredPrompt = container.querySelector('.question-answered-question')!;
    const answeredRange = document.createRange();
    answeredRange.selectNodeContents(answeredPrompt);
    selection.removeAllRanges();
    selection.addRange(answeredRange);

    const answeredCopy = dispatchCopy(answeredPrompt);
    expect(answeredCopy.prevented).toBe(true);
    expect(answeredCopy.data.get('text/html')).toBe(
      '<p>Deploy <strong>canary</strong> per <a href="https://example.com/runbook">runbook</a>?</p>',
    );
  });

  it('excludes hidden children of closed details (such as page-reply structured data) from cross-message copies until expanded', async () => {
    await mountChat([
      {
        id: 'page-reply-1',
        threadId: 'thread',
        kind: 'user',
        state: 'complete',
        text: 'Approved release **v2**.',
        message: {
          type: 'text',
          text: 'Approved release **v2**.',
          page: {
            path: 'review.html',
            sha256: 'abc123def4567890',
            text: 'Approved release **v2**.',
            reviewed: true,
            data: { secret: 'collapsed-json-value', approved: true },
          },
        },
        at: '2026-12-03T18:00:00Z',
      },
      {
        id: 'reply-2',
        threadId: 'thread',
        kind: 'assistant',
        state: 'complete',
        text: 'Deploying **now**.',
        at: '2026-12-03T18:01:00Z',
      },
    ]);

    const details = container.querySelector<HTMLDetailsElement>('details.page-reply-data')!;
    expect(details.open).toBe(false);

    // 1. Cross-message selection while Structured data is closed excludes the hidden JSON <pre>.
    const start = findText('Approved release ');
    const end = findText('now');
    selectRange(start, 0, end, end.data.length);
    const closedCopy = dispatchCopy(container.querySelector('.messages')!);
    expect(closedCopy.prevented).toBe(true);
    expect(closedCopy.data.get('text/plain')).toContain('Approved release v2.');
    expect(closedCopy.data.get('text/plain')).toContain('Deploying now');
    expect(closedCopy.data.get('text/plain')).not.toContain('collapsed-json-value');
    expect(closedCopy.data.get('text/html')).toContain('<strong>v2</strong>');
    expect(closedCopy.data.get('text/html')).toContain('<strong>now</strong>');
    expect(closedCopy.data.get('text/html')).not.toContain('collapsed-json-value');
    expect(closedCopy.data.get('text/html')).not.toContain('<pre>');

    // 2. Selection starting inside closed <summary> and ending inside hidden <pre> keeps only summary text.
    const summaryText = findText('Structured data', details);
    const hiddenJsonText = findText('collapsed-json-value', details);
    selectRange(summaryText, 0, hiddenJsonText, hiddenJsonText.data.length);
    const summaryToHidden = dispatchCopy(container.querySelector('.messages')!);
    expect(summaryToHidden.prevented).toBe(true);
    expect(summaryToHidden.data.get('text/plain')).toBe('Structured data');
    expect(summaryToHidden.data.get('text/plain')).not.toContain('collapsed-json-value');

    // 3. Once the user expands <details>, its structured JSON becomes visible and copyable.
    details.open = true;
    selectRange(start, 0, end, end.data.length);
    const openCopy = dispatchCopy(container.querySelector('.messages')!);
    expect(openCopy.prevented).toBe(true);
    expect(openCopy.data.get('text/plain')).toContain('collapsed-json-value');
    expect(openCopy.data.get('text/html')).toContain('<pre>');
    expect(openCopy.data.get('text/html')).toContain('collapsed-json-value');
  });
});
