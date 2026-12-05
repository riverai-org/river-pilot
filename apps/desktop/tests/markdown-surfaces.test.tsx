// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { UserMessage } from '../src/ThreadChat';
import { Markdown } from '../src/Markdown';
import { QuestionCard } from '../src/QuestionCard';
import { PeerMessage } from '../src/PeerMessage';
import { NeedsYou } from '../src/NeedsYou';
import { groupPeers } from '../src/peerRows';
import { ThreadTitles } from '../src/hooks';
import { copyRichText, copyText } from '../src/clipboard';
import { invoke } from '@tauri-apps/api/core';
import { workflow } from '../src/api';
import type { Item, NeedsHuman, Thread } from '../src/types';

vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn().mockResolvedValue({ path: '/repo/src/main.rs', kind: 'file' }),
}));
vi.mock('../src/clipboard', () => ({
  copyText: vi.fn().mockResolvedValue(undefined),
  copyRichText: vi.fn().mockResolvedValue(undefined),
}));
// An open peer message from a thread follows the PR index for its writer's repositories.
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock('../src/api', () => ({
  workflow: vi.fn().mockResolvedValue({}),
  act: vi.fn().mockResolvedValue({}),
}));

let container: HTMLDivElement;
let root: Root;
const fail = (error: unknown) => {
  throw error;
};
const openDocument = vi.fn();
const source =
  '**重要** and *emphasis*, ~~removed~~, `inline`.\n\n```ts\nconst answer = 42;\n```\n\n- first\n- second\n\n[source](src/main.rs#L3)';

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it.each(['user', 'peer'] as const)(
  'renders %s Markdown, preserves thread mentions and copies original source',
  async (kind) => {
    const item: Item = {
      id: 'message',
      threadId: 'thread',
      kind,
      state: 'complete',
      text: `${source}\n\n[@Related](thread:related)`,
      ...(kind === 'peer' ? { from: 'related' } : {}),
    };
    await act(async () =>
      root.render(
        <ThreadTitles.Provider value={{ related: 'Related thread' }}>
          <UserMessage item={item} cwd="/repo" openDocument={openDocument} fail={fail} />
        </ThreadTitles.Provider>,
      ),
    );
    const body = container.querySelector('.user-text')!;
    expect(body.querySelector('strong')?.textContent).toBe('重要');
    expect(body.querySelector('em')?.textContent).toBe('emphasis');
    expect(body.querySelector('del')).not.toBeNull();
    expect(body.querySelectorAll('li')).toHaveLength(2);
    expect(body.querySelector('pre code')?.textContent).toBe('const answer = 42;\n');
    expect(body.querySelector('.message-reference')?.textContent).toBe('@Related');
    expect(body.querySelector('.message-reference')?.getAttribute('title')).toBe(
      'Open Related thread',
    );
    await act(async () => body.querySelector<HTMLAnchorElement>('a.file-reference')!.click());
    expect(openDocument).toHaveBeenCalledWith('src/main.rs#L3');
    await act(async () => container.querySelector<HTMLButtonElement>('.copy-message')!.click());
    expect(copyRichText).toHaveBeenLastCalledWith(
      item.text,
      expect.stringContaining('<strong>重要</strong>'),
    );
    await act(async () => body.querySelector<HTMLButtonElement>('.copy-code')!.click());
    expect(copyText).toHaveBeenLastCalledWith('const answer = 42;\n');
  },
);

it('opens file links in Needs-you cards from the declaring thread workspace, as its chat does', async () => {
  const question: Item = {
    id: 'question',
    threadId: 'owner',
    kind: 'question',
    state: 'pending',
    text: '',
    request: {
      id: 'request',
      question: true,
      questions: [
        { id: 'q', question: 'Merge after reading [notes](docs/notes.md)?', options: [] },
      ],
    },
  };
  const need = (id: string, extra: Partial<NeedsHuman>): NeedsHuman => ({
    id,
    kind: 'decision',
    dismissed: false,
    version: 'v1',
    title: id,
    url: 'thread:owner',
    threadId: 'owner',
    threadTitle: 'Owner',
    since: '2026-11-18T12:00:00Z',
    ...extra,
  });
  const openCardDocument = vi.fn();
  await act(async () =>
    root.render(
      <NeedsYou
        needs={[
          need('decision', { question }),
          need('action', {
            declaredKind: 'action',
            body: 'Read [READINESS.md](/Users/me/evidence/READINESS.md).',
          }),
        ]}
        threads={[{ id: 'owner', title: 'Owner', status: 'idle', cwd: '/owner-repo' } as Thread]}
        warps={[]}
        selectedThreadId="board"
        openThread={vi.fn()}
        filesOf={(threadId) => ({
          cwd: threadId === 'owner' ? '/owner-repo' : undefined,
          host: null,
          openDocument: (path) => openCardDocument(threadId, path),
        })}
        fail={fail}
      />,
    ),
  );
  await act(async () => container.querySelector<HTMLButtonElement>('button.need-header')!.click());
  await act(async () =>
    container.querySelector<HTMLAnchorElement>('.need-body a.file-reference')!.click(),
  );
  expect(invoke).toHaveBeenLastCalledWith('classify_path', {
    path: '/Users/me/evidence/READINESS.md',
    cwd: '/owner-repo',
  });
  expect(openCardDocument).toHaveBeenLastCalledWith('owner', '/Users/me/evidence/READINESS.md');
  await act(async () =>
    container.querySelector<HTMLAnchorElement>('.need-question a.file-reference')!.click(),
  );
  expect(invoke).toHaveBeenLastCalledWith('classify_path', {
    path: 'docs/notes.md',
    cwd: '/owner-repo',
  });
  expect(openCardDocument).toHaveBeenLastCalledWith('owner', 'docs/notes.md');
  expect(openCardDocument).toHaveBeenCalledTimes(2);
});

const typedLines = 'line 1\nline 2\n\n```\nfirst\nsecond\n```\n\nafter';

it.each(['user', 'peer'] as const)(
  'renders typed newlines as line breaks in %s bubbles',
  async (kind) => {
    const item: Item = {
      id: 'lines',
      threadId: 'thread',
      kind,
      state: 'complete',
      text: typedLines,
      ...(kind === 'peer' ? { from: 'related' } : {}),
    };
    await act(async () => root.render(<UserMessage item={item} fail={fail} />));
    const body = container.querySelector('.user-text')!;
    const paragraphs = body.querySelectorAll('p');
    expect(paragraphs).toHaveLength(2);
    const [lines] = paragraphs;
    expect(lines.querySelectorAll('br')).toHaveLength(1);
    expect(lines.firstChild?.textContent).toBe('line 1');
    expect(lines.lastChild?.textContent).toBe('line 2');
    expect(body.querySelector('pre code')?.textContent).toBe('first\nsecond\n');
    expect(body.querySelector('pre br')).toBeNull();
  },
);

/** One line break between "line 1" and "line 2", and code kept literal. */
function expectTypedLines(body: Element) {
  const [lines] = body.querySelectorAll('p');
  expect(lines.querySelectorAll('br')).toHaveLength(1);
  expect(lines.firstChild?.textContent).toBe('line 1');
  expect(lines.lastChild?.textContent).toBe('line 2');
  expect(body.querySelector('pre br')).toBeNull();
}

it('renders typed newlines in a peer message as the transcript groups it', async () => {
  const item: Item = {
    id: 'peer-lines',
    threadId: 'thread',
    kind: 'peer',
    state: 'complete',
    text: typedLines,
    from: 'related',
  };
  const [row] = groupPeers([item]);
  expect(row).toMatchObject({ kind: 'peers' });
  await act(async () =>
    root.render(<PeerMessage row={row as Extract<typeof row, { kind: 'peers' }>} fail={fail} />),
  );
  await act(async () => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  expectTypedLines(container.querySelector('.user-text')!);
});

it('renders the River Pilot PR status block apart from the sender text', async () => {
  const prStatus =
    "PR status from River Pilot, read from GitHub (not the sender's words):\nPR #185 · 2 passed · 1 failed (macOS build) · 0 pending · head 7b92a94";
  const item: Item = {
    id: 'peer-pr',
    threadId: 'thread',
    kind: 'peer',
    state: 'complete',
    text: 'PR #185 is green.',
    from: 'related',
    peer: { kind: 'result', prStatus },
  };
  const [row] = groupPeers([item]);
  await act(async () =>
    root.render(<PeerMessage row={row as Extract<typeof row, { kind: 'peers' }>} fail={fail} />),
  );
  await act(async () => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  const block = container.querySelector('[aria-label="PR status from River Pilot"]')!;
  expect(block.querySelector('pre')?.textContent).toBe(
    'PR #185 · 2 passed · 1 failed (macOS build) · 0 pending · head 7b92a94',
  );
  expect(block.closest('.user-text')).toBeNull();
  expect(container.querySelector('.user-text')?.textContent).toBe('PR #185 is green.');
});

it('keeps soft line breaks in agent replies', async () => {
  await act(async () => root.render(<Markdown text={typedLines} />));
  const paragraphs = container.querySelectorAll('p');
  expect(paragraphs).toHaveLength(2);
  expect(container.querySelector('br')).toBeNull();
  expect(paragraphs[0].childNodes).toHaveLength(1);
});

it('keeps code literal and does not activate HTML or unsafe links in incoming messages', async () => {
  const item: Item = {
    id: 'unsafe',
    threadId: 'thread',
    kind: 'peer',
    state: 'complete',
    text: '`**literal**`\n\n<script>alert(1)</script>\n\n[unsafe](javascript:alert%281%29)',
  };
  await act(async () => root.render(<UserMessage item={item} fail={fail} />));
  expect(container.querySelector('code')?.textContent).toBe('**literal**');
  expect(container.querySelector('code strong')).toBeNull();
  expect(container.querySelector('script')).toBeNull();
  expect(container.querySelector('[href^="javascript:"]')).toBeNull();
});

it('formats question prompts and choices without nesting controls or changing submitted values', async () => {
  const option = '**Use** `safe` [reference](https://example.com)';
  const item: Item = {
    id: 'question',
    threadId: 'thread',
    kind: 'question',
    state: 'pending',
    text: source,
    request: {
      id: 'question',
      question: true,
      questions: [
        {
          id: 'q',
          question: source,
          options: [option, '![Use the second configuration](configuration.png)'],
        },
      ],
    },
  };
  await act(async () =>
    root.render(<QuestionCard item={item} cwd="/repo" openDocument={openDocument} fail={fail} />),
  );
  const fieldset = container.querySelector('fieldset')!;
  expect(
    document.getElementById(fieldset.getAttribute('aria-labelledby')!)?.querySelector('strong'),
  ).not.toBeNull();
  expect(fieldset.querySelector('pre code')).not.toBeNull();
  const choice = fieldset.querySelector<HTMLButtonElement>('.question-option')!;
  expect(choice.querySelector('strong')?.textContent).toBe('Use');
  expect(choice.querySelector('code')?.textContent).toBe('safe');
  expect(choice.querySelector('a, button, p, pre, div')).toBeNull();
  const imageChoice = fieldset.querySelectorAll('.question-option')[1];
  expect(imageChoice.textContent).toContain('Use the second configuration');
  expect(imageChoice.querySelector('img')).toBeNull();
  const copy = fieldset.querySelector<HTMLButtonElement>('.copy-code')!;
  const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  await act(async () => {
    copy.dispatchEvent(enter);
  });
  expect(enter.defaultPrevented).toBe(false);
  expect(workflow).not.toHaveBeenCalled();
  await act(async () => {
    copy.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
  });
  expect(choice.getAttribute('aria-pressed')).toBe('false');
  await act(async () => choice.click());
  await act(async () => container.querySelector<HTMLButtonElement>('[type="submit"]')!.click());
  expect(invoke).toHaveBeenCalledWith('compose_answer', {
    answer: expect.objectContaining({
      threadId: 'thread',
      question: 'question',
      answers: { q: { selected: [option], text: '' } },
    }),
  });
  await act(async () =>
    root.render(<QuestionCard item={{ ...item, state: 'resolved' }} fail={fail} />),
  );
  expect(container.querySelector('.question-answered-question strong')).not.toBeNull();
});

it('keeps image-preview portal keys out of question submission and choice shortcuts', async () => {
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  const item: Item = {
    id: 'preview-question',
    text: 'Preview question',
    threadId: 'thread',
    kind: 'question',
    state: 'pending',
    request: {
      id: 'preview-question',
      question: true,
      questions: [
        {
          id: 'q',
          question: '![Diagram](https://example.com/diagram.png)',
          options: ['First', 'Second'],
        },
      ],
    },
  };
  await act(async () => root.render(<QuestionCard item={item} fail={fail} />));
  const choices = container.querySelectorAll<HTMLButtonElement>('.question-option');
  await act(async () => choices[0].click());
  await act(async () => container.querySelector<HTMLButtonElement>('.image-thumbnail')!.click());
  const close = document.querySelector<HTMLButtonElement>(
    'dialog [aria-label="Close image preview"]',
  )!;
  expect(close).not.toBeNull();
  expect(container.contains(close)).toBe(false);
  const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  await act(async () => {
    close.dispatchEvent(enter);
  });
  expect(enter.defaultPrevented).toBe(false);
  expect(workflow).not.toHaveBeenCalled();
  const letter = new KeyboardEvent('keydown', { key: 'b', bubbles: true, cancelable: true });
  await act(async () => {
    close.dispatchEvent(letter);
  });
  expect(letter.defaultPrevented).toBe(false);
  expect(choices[0].getAttribute('aria-pressed')).toBe('true');
  expect(choices[1].getAttribute('aria-pressed')).toBe('false');
  await act(async () => close.click());
  expect(document.querySelector('dialog')).toBeNull();
});

it('places a time in a pending question by when it was asked, not when it is read', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-11-08T09:00:00Z'));
  try {
    const question = 'Ready to release by 18:53 UTC?';
    const item: Item = {
      id: 'timed-question',
      threadId: 'thread',
      kind: 'question',
      state: 'pending',
      text: question,
      at: '2026-11-06T18:23:00Z',
      request: { id: 'timed-question', question: true, questions: [{ id: 'q', question }] },
    };
    await act(async () => root.render(<QuestionCard item={item} fail={fail} />));
    expect(container.querySelector('.question-prompt time')?.getAttribute('datetime')).toBe(
      '2026-11-06T18:53:00.000Z',
    );
    await act(async () =>
      root.render(<QuestionCard item={{ ...item, state: 'resolved' }} fail={fail} />),
    );
    expect(
      container.querySelector('.question-answered-question time')?.getAttribute('datetime'),
    ).toBe('2026-11-06T18:53:00.000Z');
  } finally {
    vi.useRealTimers();
  }
});
