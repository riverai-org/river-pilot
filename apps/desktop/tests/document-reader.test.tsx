// @vitest-environment jsdom
import { act, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { collectHeadings, DocumentReaderLayout } from '../src/DocumentOutline';
import { DocumentReader } from '../src/DocumentReader';
import { knownPrs, UNKNOWN_PRS } from '../src/githubRepositories';
import { ThreadTitles } from '../src/hooks';
import { createNavigation, savedThreadLocation } from '../src/navigation';
import { PeerExchange } from '../src/PeerMessage';
import { latestPeerReplyId } from '../src/peerRows';
import {
  deleteReaderDocument,
  getReaderDocument,
  readerTitle,
  setReaderDocument,
  shouldOfferReader,
} from '../src/readerStore';
import type { Item } from '../src/types';
import {
  clearSessionWorkspaces,
  loadWorkspace,
  persistableWorkspace,
  rememberWorkspace,
  savedWorkspace,
  type WorkspaceState,
} from '../src/workspace';

let resizeCallbacks: Set<() => void>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false }));
  resizeCallbacks = new Set();
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private readonly cb: () => void) {
        resizeCallbacks.add(cb);
      }
      observe() {}
      disconnect() {
        resizeCallbacks.delete(this.cb);
      }
    },
  );
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    cb(0);
    return 1;
  });
  vi.stubGlobal('cancelAnimationFrame', () => {});
});

afterEach(() => {
  clearSessionWorkspaces();
  localStorage.clear();
  vi.unstubAllGlobals();
});

it('detects structured or long replies while ignoring fenced code comments (LF and CRLF) and extracts clean titles', () => {
  expect(shouldOfferReader('')).toBe(false);
  expect(shouldOfferReader('Done — tests pass.')).toBe(false);
  expect(shouldOfferReader('```bash\n# shell comment\necho ok\n```')).toBe(false);
  expect(shouldOfferReader('```bash\r\n# windows crlf comment\r\necho ok\r\n```')).toBe(false);
  expect(shouldOfferReader('~~~python\n# not a heading\nprint(1)\n~~~')).toBe(false);
  expect(shouldOfferReader('x'.repeat(600))).toBe(true);
  expect(shouldOfferReader('## 1. Architecture\n\nDetails.')).toBe(true);
  expect(shouldOfferReader('| A | B |\n| --- | --- |\n| 1 | 2 |')).toBe(true);

  expect(readerTitle('## 1. **Storage** & `Sync` [Spec](https://example.com)', 'Fallback')).toBe(
    '1. Storage & Sync Spec',
  );
  expect(readerTitle('```sh\r\n# crlf comment\r\n```\r\nPlain text.', 'Design Review')).toBe(
    'Design Review',
  );
  expect(readerTitle('Plain paragraph with no headings.', 'Design Review')).toBe('Design Review');
});

it('finds the newest visible outgoing peer reply and ignores collapsed spans', () => {
  const mk = (id: string, extra: Partial<Item>): Item => ({
    id,
    threadId: 'worker',
    kind: 'assistant',
    state: 'complete',
    text: 'text',
    ...extra,
  });
  expect(
    latestPeerReplyId([
      mk('r1', { to: 'caller' }),
      mk('h1', { reply: true }),
      mk('r2', { to: 'caller' }),
      { kind: 'collapsed', entries: [mk('r3-bg', { to: 'caller', display: 'background' })] },
    ]),
  ).toBe('r2');
  expect(latestPeerReplyId([mk('h1', { reply: true })])).toBeUndefined();
});

it('bounds readerStore to 32 entries and strips ephemeral reader tabs on persistence and reload', () => {
  for (let i = 0; i < 36; i++) {
    setReaderDocument({
      threadId: 'lru-thread',
      itemId: `item-${i}`,
      title: `Doc ${i}`,
      text: `Body ${i}`,
      host: null,
    });
  }
  expect(getReaderDocument('lru-thread', 'item-0')).toBeUndefined();
  expect(getReaderDocument('lru-thread', 'item-35')?.title).toBe('Doc 35');
  deleteReaderDocument('lru-thread', 'item-35');
  expect(getReaderDocument('lru-thread', 'item-35')).toBeUndefined();

  const state: WorkspaceState = {
    tabs: [
      { id: 'work', kind: 'work' },
      { id: 'reader:t1:dead', kind: 'reader', threadId: 't1', itemId: 'dead', title: 'Stale' },
    ],
    active: 'reader:t1:dead',
    document: '',
  };
  const persisted = persistableWorkspace(state);
  expect(persisted.tabs.map((tab) => tab.kind)).toEqual(['work']);
  expect(persisted.active).toBe('work');

  // Even if an older session stored a reader tab in localStorage or sessionStorage, reload drops it.
  localStorage.setItem('river-pilot-workspace-t1', JSON.stringify(state));
  expect(savedWorkspace(localStorage.getItem('river-pilot-workspace-t1')).tabs).toHaveLength(1);
  expect(savedThreadLocation('t1').document).toBeUndefined();

  const mem = new Map<string, string>();
  const storage = {
    getItem: (k: string) => mem.get(k) ?? null,
    setItem: (k: string, v: string) => {
      mem.set(k, v);
    },
  };
  mem.set(
    'river-pilot-navigation',
    JSON.stringify({
      back: [],
      current: { location: { thread: 't1', document: state.tabs[1] } },
      forward: [],
    }),
  );
  const nav = createNavigation({ thread: 't1' }, storage);
  expect(nav.getState().current.location.document).toBeUndefined();
});

it('preserves live reader tabs across thread switches while omitting them from localStorage', () => {
  setReaderDocument({
    threadId: 'thread-a',
    itemId: 'reply-live',
    title: 'Design Spec',
    text: '## Spec\n\nBody.',
    host: null,
  });
  const liveState: WorkspaceState = {
    tabs: [
      { id: 'work', kind: 'work' },
      {
        id: 'reader:thread-a:reply-live',
        kind: 'reader',
        threadId: 'thread-a',
        itemId: 'reply-live',
        title: 'Design Spec',
      },
    ],
    active: 'reader:thread-a:reply-live',
    document: '',
  };
  rememberWorkspace('thread-a', liveState);
  localStorage.setItem(
    'river-pilot-workspace-thread-a',
    JSON.stringify(persistableWorkspace(liveState)),
  );

  // Switching back to thread-a restores the active reader tab from memory.
  expect(savedThreadLocation('thread-a').document?.kind).toBe('reader');
  expect(
    loadWorkspace('thread-a', localStorage.getItem('river-pilot-workspace-thread-a')).active,
  ).toBe('reader:thread-a:reply-live');

  // localStorage never stores the ephemeral reader tab (cold restart / rollback safe).
  expect(localStorage.getItem('river-pilot-workspace-thread-a')).not.toContain('"reader"');

  // Simulating a cold restart clears session memory and cleanly restores only durable tabs.
  clearSessionWorkspaces();
  expect(savedThreadLocation('thread-a').document?.kind).toBe('work');

  // When the user explicitly selects Chat (`active: ''`) while both a durable tab and a Reader tab
  // are open, switching threads and returning preserves Chat instead of covering it with the durable tab.
  const chatSelectedState: WorkspaceState = {
    tabs: [
      { id: 'work', kind: 'work' },
      {
        id: 'reader:thread-a:reply-live',
        kind: 'reader',
        threadId: 'thread-a',
        itemId: 'reply-live',
        title: 'Design Spec',
      },
    ],
    active: '',
    document: '',
  };
  rememberWorkspace('thread-a', chatSelectedState);
  const persistedChatSelected = persistableWorkspace(chatSelectedState);
  expect(persistedChatSelected.active).toBe('');
  localStorage.setItem('river-pilot-workspace-thread-a', JSON.stringify(persistedChatSelected));
  expect(savedThreadLocation('thread-a').document).toBeUndefined();
  expect(
    loadWorkspace('thread-a', localStorage.getItem('river-pilot-workspace-thread-a')).active,
  ).toBe('');
});

it('keeps folded peer-reply excerpts searchable by Find while skipping header chrome', () => {
  const foldedReply: Item = {
    id: 'reply-folded',
    threadId: 'worker',
    kind: 'assistant',
    state: 'complete',
    to: 'caller',
    text: 'Audit complete for cache replication lag.',
  };
  const container = document.createElement('div');
  const root = createRoot(container);
  act(() =>
    root.render(
      <ThreadTitles.Provider value={{ caller: 'Coordinator' }}>
        <PeerExchange item={foldedReply} defaultExpanded={false} fail={vi.fn()} />
      </ThreadTitles.Provider>,
    ),
  );
  const excerpt = container.querySelector('.peer-reply-excerpt .tool-subject')!;
  expect(excerpt.textContent).toContain('cache replication lag');
  expect(excerpt.closest('[data-find-skip]')).toBeNull();
  expect(container.querySelector('.peer-reply-toggle')?.hasAttribute('data-find-skip')).toBe(true);
  expect(container.querySelector('.message-from')?.hasAttribute('data-find-skip')).toBe(true);
  act(() => root.unmount());
});

it('does not offer Open in Reader on streaming peer replies until complete', () => {
  const openInReader = vi.fn();
  const streamingReply: Item = {
    id: 'reply-streaming',
    threadId: 'worker',
    kind: 'assistant',
    state: 'running',
    to: 'caller',
    text: '## 1. Architecture\n\nStreaming partial draft…',
  };
  const container = document.createElement('div');
  const root = createRoot(container);
  act(() =>
    root.render(
      <ThreadTitles.Provider value={{ caller: 'Coordinator' }}>
        <PeerExchange
          item={streamingReply}
          defaultExpanded
          openInReader={openInReader}
          fail={vi.fn()}
        />
      </ThreadTitles.Provider>,
    ),
  );
  expect(container.querySelector('.open-reader-button')).toBeNull();
  expect(container.querySelector('.open-reader-meta')).toBeNull();

  act(() =>
    root.render(
      <ThreadTitles.Provider value={{ caller: 'Coordinator' }}>
        <PeerExchange
          item={{ ...streamingReply, state: 'complete' }}
          defaultExpanded
          openInReader={openInReader}
          fail={vi.fn()}
        />
      </ThreadTitles.Provider>,
    ),
  );
  expect(container.querySelector('.open-reader-button')).not.toBeNull();
  expect(container.querySelector('.open-reader-meta')).not.toBeNull();
  act(() => root.unmount());
});

it('collects headings cleanly, skips hidden clientWidth=0 measurements, and handles toggle/scroll', () => {
  const host = document.createElement('div');
  host.innerHTML = `
    <h2 data-outline-id="stale">1. Overview</h2>
    <h3>1.1 Scope</h3>
    <h2>2. Tradeoffs</h2>
    <table><tr><th><h2>Ignored Table Heading</h2></th></tr></table>
  `;
  const found = collectHeadings(host);
  expect(found.map((entry) => [entry.text, entry.depth])).toEqual([
    ['1. Overview', 0],
    ['1.1 Scope', 1],
    ['2. Tradeoffs', 0],
  ]);

  // Removing headings clears stale data-outline-id attributes too.
  host.innerHTML = '<p data-outline-id="stale">No headings</p>';
  expect(collectHeadings(host)).toEqual([]);
  expect(host.querySelector('[data-outline-id]')).toBeNull();

  function Harness({ markdownHtml }: { markdownHtml: string }) {
    const scroller = useRef<HTMLDivElement>(null);
    return (
      <DocumentReaderLayout scroller={scroller} contentKey={markdownHtml}>
        <div
          className="document-body"
          ref={scroller}
          dangerouslySetInnerHTML={{ __html: markdownHtml }}
        />
      </DocumentReaderLayout>
    );
  }

  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  act(() =>
    root.render(
      <Harness markdownHtml="<h2>Section One</h2><h3>Details</h3><h2>Section Two</h2>" />,
    ),
  );

  const shell = container.querySelector<HTMLDivElement>('.document-reader-shell')!;
  const body = container.querySelector<HTMLDivElement>('.document-body')!;
  let width = 1200;
  Object.defineProperty(shell, 'clientWidth', { get: () => width, configurable: true });
  Object.defineProperty(body, 'clientWidth', { get: () => width, configurable: true });
  act(() => resizeCallbacks.forEach((cb) => cb()));
  expect(shell.hasAttribute('data-wide')).toBe(true);

  // Hiding the tab (`clientWidth === 0`) preserves `data-wide` instead of flashing narrow.
  width = 0;
  act(() => resizeCallbacks.forEach((cb) => cb()));
  expect(shell.hasAttribute('data-wide')).toBe(true);

  expect(container.querySelectorAll('.document-outline-list button')).toHaveLength(3);
  expect(shell.classList).toContain('outline-open');

  // Collapsing hides the outline and moves focus to the non-overlapping reopen rail button.
  act(() => container.querySelector<HTMLButtonElement>('.document-outline-toggle')!.click());
  expect(container.querySelector('.document-outline')).toBeNull();
  const reopen = container.querySelector<HTMLButtonElement>('.document-outline-reopen')!;
  expect(reopen).not.toBeNull();
  expect(document.activeElement).toBe(reopen);

  act(() => reopen.click());
  expect(container.querySelector('.document-outline')).not.toBeNull();
  expect(document.activeElement).toBe(container.querySelector('.document-outline-toggle'));

  // Fewer than 3 headings omits the outline completely.
  act(() => root.render(<Harness markdownHtml="<h2>Only One</h2><h2>And Two</h2>" />));
  expect(container.querySelector('.document-outline')).toBeNull();
  expect(container.querySelector('.document-outline-reopen')).toBeNull();

  act(() => root.unmount());
  container.remove();
});

it('renders an opened reply in the unified DocumentReader with recipient, outline, and actions', () => {
  setReaderDocument({
    threadId: 'worker-1',
    itemId: 'reply-9',
    title: 'Storage & Sync Design',
    recipientId: 'chief',
    at: '2026-12-07T14:22:00Z',
    host: null,
    cwd: '/repo',
    text: [
      '## 1. Landscape',
      '',
      '| Layer | Local | Remote |',
      '| --- | --- | --- |',
      '| Cache | SQLite | Postgres |',
      '',
      '## 2. Failure Modes',
      '',
      'Cursor lag is bounded.',
      '',
      '## 3. Migration Plan',
      '',
      'Dual-write before cutover.',
    ].join('\n'),
  });

  const back = vi.fn();
  const container = document.createElement('div');
  const root = createRoot(container);
  act(() =>
    root.render(
      <ThreadTitles.Provider value={{ chief: 'Chief of Staff' }}>
        <DocumentReader
          threadId="worker-1"
          itemId="reply-9"
          fallbackTitle="Reply"
          openDocument={vi.fn()}
          onBackToChat={back}
        />
      </ThreadTitles.Provider>,
    ),
  );

  expect(container.querySelector('.reader-header-title')?.textContent).toBe(
    'Storage & Sync Design',
  );
  expect(container.querySelector('.reader-header-recipient')?.textContent).toContain(
    'Chief of Staff',
  );
  expect(container.querySelector('.reader-preview table')).not.toBeNull();
  expect(container.querySelectorAll('.document-outline-list button')).toHaveLength(3);

  const chatButton = [...container.querySelectorAll<HTMLButtonElement>('.reader-action')].find(
    (btn) => btn.textContent === 'Chat',
  );
  act(() => chatButton!.click());
  expect(back).toHaveBeenCalledOnce();

  act(() => root.unmount());
});

it('links short-name and bare PR references in DocumentReader when PR context is known, and leaves them plain when unknown', () => {
  const repoUrl = 'https://github.com/acme/app';
  const hardware = 'https://github.com/acme/hardware';
  setReaderDocument({
    threadId: 'worker-pr',
    itemId: 'reply-known',
    title: 'PR links',
    host: null,
    repoUrl,
    repositories: [hardware],
    prs: knownPrs([`${repoUrl}/pull/42`]),
    listed: [repoUrl, hardware],
    text: 'Ship #42 and hardware#14.',
  });
  const container = document.createElement('div');
  const root = createRoot(container);
  act(() =>
    root.render(
      <DocumentReader
        threadId="worker-pr"
        itemId="reply-known"
        fallbackTitle="Reply"
        openDocument={vi.fn()}
      />,
    ),
  );
  const hrefs = () =>
    [...container.querySelectorAll('.reader-preview a')].map((a) => [
      a.textContent,
      a.getAttribute('href'),
    ]);
  expect(hrefs()).toEqual([
    ['#42', `${repoUrl}/pull/42`],
    ['hardware#14', `${hardware}/pull/14`],
  ]);

  setReaderDocument({
    threadId: 'worker-pr',
    itemId: 'reply-unknown',
    title: 'PR links unknown',
    host: null,
    repoUrl,
    repositories: [hardware],
    prs: UNKNOWN_PRS,
    listed: [repoUrl, hardware],
    text: 'Ship #42, hardware#14, and acme/hardware#15.',
  });
  act(() =>
    root.render(
      <DocumentReader
        threadId="worker-pr"
        itemId="reply-unknown"
        fallbackTitle="Reply"
        openDocument={vi.fn()}
      />,
    ),
  );
  expect(hrefs()).toEqual([['acme/hardware#15', `${hardware}/pull/15`]]);

  act(() => root.unmount());
});
