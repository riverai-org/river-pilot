// @vitest-environment jsdom
import { act, Profiler, useEffect, type ProfilerOnRenderCallback } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { act as appAction } from '../src/api';
import { invoke } from '@tauri-apps/api/core';
import { groupWork } from '../src/WorkBlock';
import {
  createTranscriptCache,
  type TranscriptPage,
  type TranscriptRange,
} from '../src/transcripts';
import { DaemonCapabilities } from '../src/hooks';
import { rowsStore } from '../src/rows';
import { resetTurnPaging } from '../src/useTurns';
import { flushDrafts } from '../src/composerDrafts';
import { setReportOverComposer } from '../src/reportPlacement';
import {
  defaultConfig,
  type Item,
  type QueuedMessage,
  type Thread,
  type ThreadDetails,
} from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

const markdown = vi.hoisted(() => ({ renders: 0, mounts: 0 }));
vi.mock('../src/Markdown', () => ({
  Markdown: ({ text, cwd }: { text: string; cwd?: string }) => {
    markdown.renders++;
    useEffect(() => {
      markdown.mounts++;
    }, []);
    return <p data-cwd={cwd}>{text}</p>;
  },
}));
vi.mock('../src/WorkBlock', async (original) => {
  const module = await original<typeof import('../src/WorkBlock')>();
  return { ...module, groupWork: vi.fn(module.groupWork) };
});
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async () => null),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({
    docs: [],
    skills: [{ name: 'review', path: '/skills/review', description: 'Review changes' }],
    invalidSkills: [],
  })),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const fork = vi.fn(async () => {});
const openPalette = vi.fn();
const durations: number[] = [];
const profile: ProfilerOnRenderCallback = (_id, _phase, duration) => durations.push(duration);

function makeThread(): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'Large history',
    cwd: '/tmp',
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

function history(threadId: string, turns: number): Item[] {
  return Array.from({ length: turns }, (_, turn) => {
    const base = { threadId, state: 'complete' as const, at: '2026-10-02T14:00:00Z' };
    return [
      {
        ...base,
        id: `user-${turn}`,
        seq: turn * 4,
        kind: 'user' as const,
        text: `Request ${turn}`,
      },
      {
        ...base,
        id: `reasoning-${turn}`,
        seq: turn * 4 + 1,
        kind: 'reasoning' as const,
        text: 'Inspect the files and validate the change. '.repeat(20),
      },
      {
        ...base,
        id: `tool-${turn}`,
        seq: turn * 4 + 2,
        kind: 'tool' as const,
        text: 'Validation output\n'.repeat(40),
        tool: { name: 'bash', arguments: { command: 'pnpm test' } },
      },
      {
        ...base,
        id: `assistant-${turn}`,
        seq: turn * 4 + 3,
        kind: 'assistant' as const,
        text: `## Result ${turn}\n\nImplemented and validated.\n\n- Test passed\n`.repeat(8),
      },
    ];
  }).flat();
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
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
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('keeps composer focus and the dock when a decision arrives, whether or not its thread waits on it', async () => {
  const thread = makeThread();
  const transcripts = createTranscriptCache(async (threadId) => ({
    threadId,
    items: [],
    before: null,
  }));
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => thread)}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
      />,
    ),
  );
  const composer = container.querySelector<HTMLTextAreaElement>('.composer textarea')!;
  composer.focus();
  const decision: Item = {
    id: 'decision',
    threadId: thread.id,
    kind: 'question',
    text: 'Choose a target',
    state: 'pending',
    seq: 1,
    request: {
      id: 'decision',
      question: true,
      blocking: false,
      questions: [
        { id: 'target', question: 'Choose a target', options: ['Staging', 'Production'] },
      ],
    },
  };
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: decision }));
  expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('1');
  expect(container.querySelector('.messages .message.question')).toBeNull();
  expect(document.activeElement).toBe(composer);
  expect(container.querySelector('.question-paused')).toBeNull();
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: { ...decision, request: { ...decision.request!, blocking: true } },
    }),
  );
  expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('1');
  expect(container.querySelector('.question-panel')).toBeNull();
  expect(container.querySelector('.messages .message.question')).toBeNull();
  expect(document.activeElement).toBe(composer);
});

it('loads older pages to reveal the latest human reply and keeps that target while work continues', async () => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const thread = makeThread();
  const reply: Item = {
    id: 'reply',
    threadId: thread.id,
    kind: 'assistant',
    state: 'complete',
    text: 'Ready for review',
    seq: 1,
    reply: true,
  };
  const progress: Item = { ...reply, id: 'progress', seq: 2, reply: false };
  const fetch = vi.fn(async (threadId: string, before?: number) => ({
    threadId,
    items: before === undefined ? [progress] : [reply],
    before: before === undefined ? 2 : null,
    latestReplyId: before === undefined ? reply.id : undefined,
  }));
  const transcripts = createTranscriptCache(fetch);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => thread)}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
        revealLatest
      />,
    ),
  );
  expect(fetch.mock.calls).toEqual([
    [thread.id, undefined],
    [thread.id, 2],
  ]);
  expect(transcripts.get(thread.id).latestReplyId).toBe(reply.id);
  expect(container.querySelector('[data-item-id="reply"].search-revealed')).not.toBeNull();
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: { ...reply, id: 'new-reply', seq: 3 },
    }),
  );
  expect(container.querySelector('[data-item-id="reply"].search-revealed')).not.toBeNull();
  expect(container.querySelector('[data-item-id="new-reply"].search-revealed')).toBeNull();
  expect(fail).not.toHaveBeenCalled();
});

it('reads rows back to reveal the latest human reply when the thread is shown from its rows', async () => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const thread = makeThread();
  const row = (seq: number, entry: object) => ({
    seq: 1,
    tbl: 'turns',
    key: JSON.stringify([thread.id, seq]),
    row: {
      thread_id: thread.id,
      seq,
      through: seq,
      items: 1,
      shown: 1,
      body: { entries: [{ seq, state: 'complete', ...entry }] },
    },
  });
  const pulls: unknown[] = [];
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'pull') return null;
    const read = (args as { args: { before?: number; full?: boolean } }).args;
    pulls.push(read);
    return read.before === undefined
      ? {
          entries: [row(2, { kind: 'assistant', id: 'progress', text: 'Still working' })],
          before: 2,
          latestReplyId: 'reply',
          related: [],
        }
      : {
          entries: [
            row(1, { kind: 'assistant', id: 'reply', text: 'Ready for review', reply: true }),
          ],
          before: null,
          related: [],
        };
  });
  const fetch = vi.fn();
  const transcripts = createTranscriptCache(fetch);
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
            revealLatest
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(fetch).not.toHaveBeenCalled();
    expect(pulls).toMatchObject([{ full: true }, { full: true, before: 2 }]);
    expect(container.querySelector('[data-item-id="reply"].search-revealed')).not.toBeNull();
    expect(fail).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('names a running call held in an unread span of rows, so Jump opens that span', async () => {
  const thread = { ...makeThread(), status: 'running' as const, runningTools: ['call-1'] };
  const row = (seq: number, entries: object[]) => ({
    seq: 1,
    tbl: 'turns',
    key: JSON.stringify([thread.id, seq]),
    row: { thread_id: thread.id, seq, through: seq + 9, items: 10, shown: 1, body: { entries } },
  });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            row(1, [
              { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
              { kind: 'work', id: 'w1', seq: 2, through: 10, events: 9, unfinished: 0 },
              { kind: 'assistant', id: 'mid', seq: 11, state: 'complete', text: 'Halfway' },
              { kind: 'work', id: 'w2', seq: 12, through: 20, events: 9, unfinished: 1 },
            ]),
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const call: Item = {
    id: 'call-1',
    threadId: thread.id,
    kind: 'tool',
    state: 'running',
    text: '',
    seq: 5,
    tool: { name: 'bash', arguments: {} },
  };
  const transcripts = createTranscriptCache(vi.fn());
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[call]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    const blocks = [...container.querySelectorAll('.work-block')];
    expect(blocks.map((block) => block.getAttribute('data-running-calls'))).toEqual([
      'call-1',
      null,
    ]);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('shows a running call Jump asked for once its unread span reads, however late', async () => {
  const thread = {
    ...makeThread(),
    status: 'running' as const,
    runningTools: ['call-1'],
  };
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 1]),
              row: {
                thread_id: thread.id,
                seq: 1,
                through: 11,
                items: 11,
                shown: 2,
                body: {
                  entries: [
                    {
                      kind: 'user',
                      id: 'ask',
                      seq: 1,
                      state: 'complete',
                      text: 'Go',
                      at: '2026-01-01T00:00:00Z',
                    },
                    { kind: 'work', id: 'w1', seq: 2, through: 10, events: 9, unfinished: 1 },
                    { kind: 'assistant', id: 'mid', seq: 11, state: 'complete', text: 'Halfway' },
                  ],
                },
              },
            },
          ],
          before: null,
          related: [],
        }
      : null,
  );
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('CSS', { escape: (value: string) => value, supports: () => false });
  const call: Item = {
    id: 'call-1',
    threadId: thread.id,
    kind: 'tool',
    state: 'running',
    text: '',
    seq: 5,
    tool: { name: 'bash', arguments: { command: 'sleep 600' } },
  };
  const scrolled = vi.fn();
  Element.prototype.scrollIntoView = scrolled;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) =>
    setTimeout(() => callback(performance.now()), 0),
  );
  const ranges: { range: TranscriptRange; resolve: (page: TranscriptPage) => void }[] = [];
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    (_, range) => new Promise((resolve) => ranges.push({ range, resolve })),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[call]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    await act(async () => container.querySelector<HTMLButtonElement>('.running-count')!.click());
    const jump = [...document.querySelectorAll<HTMLButtonElement>('.running-row button')].find(
      (button) => button.textContent === 'Jump',
    )!;
    await act(async () => jump.click());
    // Far longer than any frame budget: the reveal waits on the read, not the clock.
    for (let wait = 0; wait < 200; wait++)
      await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    expect(container.querySelector('[data-call-id="call-1"]')).toBeNull();
    for (let round = 0; round < 4 && !container.querySelector('[data-call-id="call-1"]'); round++) {
      for (const { range, resolve } of ranges.splice(0))
        resolve({
          threadId: thread.id,
          items:
            'item' in range || (range.from <= 5 && (range.through ?? Infinity) >= 5) ? [call] : [],
          before: null,
        });
      for (let wait = 0; wait < 10; wait++)
        await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    }
    const cell = container.querySelector('[data-call-id="call-1"]');
    expect(cell).not.toBeNull();
    expect(scrolled.mock.contexts).toContain(cell);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
    delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  }
});

it('shows an accepted answer the thread has not read when its question is older than the rows', async () => {
  const thread = makeThread();
  const question: Item = {
    id: 'ask',
    threadId: thread.id,
    kind: 'question',
    text: 'Ship it?',
    state: 'resolved',
    seq: 3,
    doneAt: '2026-01-01T00:00:00Z',
    request: {
      id: 'ask',
      question: true,
      questions: [
        {
          id: 'ask',
          question: 'Ship it?',
          options: ['Yes', 'No'],
          answer: { selected: ['Yes'], text: '' },
        },
      ],
    },
  };
  const consumed = {
    kind: 'user',
    id: 'answer-ask',
    answerTo: 'ask',
    seq: 60,
    state: 'complete',
    text: 'Yes',
    message: {
      type: 'answer',
      question: 'ask',
      questions: question.request!.questions,
      via: 'question',
    },
  };
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 50]),
              row: {
                thread_id: thread.id,
                seq: 50,
                through: 51,
                items: 2,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'go', seq: 50, state: 'complete', text: 'Go' },
                    { kind: 'assistant', id: 'done', seq: 51, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: 50,
          related: [],
        }
      : null,
  );
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async () => ({ threadId: thread.id, items: [question], before: null }),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  rowsStore.apply({
    entries: [
      {
        seq: 1,
        tbl: 'queued_messages',
        key: 'answer-ask',
        row: {
          rowid: 1,
          body: {
            id: 'answer-ask',
            threadId: thread.id,
            prompt: 'Yes',
            skills: [],
            attachments: [],
            state: 'queued',
            answerTo: 'ask',
          },
        },
      },
    ],
    through: 0,
  });
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(fetchRange.mock.calls).toEqual([[thread.id, { item: 'ask' }]]);
    const answers = () => container.querySelectorAll('.messages [data-item-id="answer-ask"]');
    expect(answers()).toHaveLength(1);
    expect(answers()[0].querySelector('.answer-value')?.textContent).toBe('Yes');
    // The thread reads it: its row replaces the one the window stood in for.
    await act(async () =>
      rowsStore.apply({
        entries: [
          {
            seq: 2,
            tbl: 'turns',
            key: JSON.stringify([thread.id, 60]),
            row: {
              thread_id: thread.id,
              seq: 60,
              through: 60,
              items: 1,
              shown: 1,
              body: { entries: [consumed] },
            },
          },
          { seq: 3, tbl: 'queued_messages', key: 'answer-ask', row: null },
        ],
        through: 0,
      }),
    );
    expect(answers()).toHaveLength(1);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
    rowsStore.apply({
      entries: [{ seq: 4, tbl: 'queued_messages', key: 'answer-ask', row: null }],
      through: 0,
    });
  }
});

it('reads the question of an unread answer again when a reread voids the read in flight', async () => {
  const thread = makeThread();
  const question: Item = {
    id: 'ask',
    threadId: thread.id,
    kind: 'question',
    text: 'Ship it?',
    state: 'resolved',
    seq: 3,
    doneAt: '2026-01-01T00:00:00Z',
    request: {
      id: 'ask',
      question: true,
      questions: [
        {
          id: 'ask',
          question: 'Ship it?',
          options: ['Yes', 'No'],
          answer: { selected: ['Yes'], text: '' },
        },
      ],
    },
  };
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 50]),
              row: {
                thread_id: thread.id,
                seq: 50,
                through: 51,
                items: 2,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'go', seq: 50, state: 'complete', text: 'Go' },
                    { kind: 'assistant', id: 'done', seq: 51, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: 50,
          related: [],
        }
      : null,
  );
  const reads: ((page: TranscriptPage) => void)[] = [];
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    () => new Promise((resolve) => reads.push(resolve)),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  rowsStore.apply({
    entries: [
      {
        seq: 11,
        tbl: 'queued_messages',
        key: 'answer-ask',
        row: {
          rowid: 1,
          body: {
            id: 'answer-ask',
            threadId: thread.id,
            prompt: 'Yes',
            skills: [],
            attachments: [],
            state: 'queued',
            answerTo: 'ask',
          },
        },
      },
    ],
    through: 0,
  });
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(fetchRange).toHaveBeenCalledTimes(1);
    await act(async () => transcripts.reread([thread.id]));
    await act(async () => {});
    expect(fetchRange).toHaveBeenCalledTimes(2);
    await act(async () => {
      for (const resolve of reads.splice(0))
        resolve({ threadId: thread.id, items: [question], before: null });
    });
    await act(async () => {});
    expect(container.querySelectorAll('.messages [data-item-id="answer-ask"]')).toHaveLength(1);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
    rowsStore.apply({
      entries: [{ seq: 14, tbl: 'queued_messages', key: 'answer-ask', row: null }],
      through: 0,
    });
  }
});

it('reads an earlier active span only up to the row after it', async () => {
  const thread = { ...makeThread(), status: 'running' as const };
  const row = (seq: number, through: number, entries: object[]) => ({
    seq: 1,
    tbl: 'turns',
    key: JSON.stringify([thread.id, seq]),
    row: {
      thread_id: thread.id,
      seq,
      through,
      items: through - seq + 1,
      shown: 1,
      body: { entries },
    },
  });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            row(1, 500, [
              { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
              { kind: 'work', id: 'w1', seq: 2, through: 10, events: 9, unfinished: 1 },
              { kind: 'assistant', id: 'mid', seq: 11, state: 'complete', text: 'Halfway' },
              { kind: 'work', id: 'w2', seq: 12, through: 500, events: 489, unfinished: 0 },
            ]),
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async () => ({ threadId: thread.id, items: [], before: null }),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    const first = container.querySelector<HTMLDetailsElement>('.work-block')!;
    await act(async () => {
      first.open = true;
      first.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {});
    expect(fetchRange).toHaveBeenCalledWith(thread.id, { from: 2, through: 10 });
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('reads an active span up to a row that arrived after it was shown', async () => {
  const thread = { ...makeThread(), status: 'running' as const };
  const row = (seq: number, through: number, entries: object[]) => ({
    seq: 1,
    tbl: 'turns',
    key: JSON.stringify([thread.id, seq]),
    row: {
      thread_id: thread.id,
      seq,
      through,
      items: through - seq + 1,
      shown: 1,
      body: { entries },
    },
  });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            row(1, 10, [
              { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
              { kind: 'work', id: 'w1', seq: 2, through: 10, events: 9, unfinished: 1 },
            ]),
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async () => ({ threadId: thread.id, items: [], before: null }),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    await act(async () =>
      rowsStore.apply({
        entries: [
          {
            ...row(11, 500, [
              { kind: 'assistant', id: 'later', seq: 11, state: 'complete', text: 'Later' },
              { kind: 'work', id: 'w2', seq: 12, through: 500, events: 489, unfinished: 0 },
            ]),
            seq: 2,
          },
        ],
        through: 0,
      }),
    );
    const first = container.querySelector<HTMLDetailsElement>('.work-block')!;
    await act(async () => {
      first.open = true;
      first.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {});
    expect(fetchRange).toHaveBeenCalledWith(thread.id, { from: 2, through: 10 });
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('shows the work the window holds newer than every row without reading it', async () => {
  const thread = makeThread();
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 1]),
              row: {
                thread_id: thread.id,
                seq: 1,
                through: 4,
                items: 4,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
                    { kind: 'work', id: 'w1', seq: 2, through: 3, events: 2, unfinished: 0 },
                    { kind: 'assistant', id: 'done', seq: 4, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const digest = (id: string, seq: number): Item => ({
    id,
    threadId: thread.id,
    kind: 'peer',
    state: 'complete',
    from: 'captain',
    peer: { kind: 'watch' },
    text: `Digest ${seq}`,
    seq,
  });
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>();
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[digest('digest-a', 10), digest('digest-b', 11)]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    const spans = [...container.querySelectorAll('.work-block')];
    expect(spans.map((span) => span.getAttribute('data-scroll-items'))).toEqual([
      '',
      'digest-a digest-b',
    ]);
    expect(fetchRange).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('shows a span of rows whose every event the window holds without reading it', async () => {
  const thread = makeThread();
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 1]),
              row: {
                thread_id: thread.id,
                seq: 1,
                through: 5,
                items: 5,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
                    { kind: 'work', id: 'think', seq: 2, through: 4, events: 2, unfinished: 0 },
                    { kind: 'assistant', id: 'done', seq: 5, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const held: Item[] = [
    { id: 'think', threadId: thread.id, kind: 'reasoning', state: 'complete', text: '', seq: 2 },
    ...[3, 4].map((seq): Item => ({
      id: `call-${seq}`,
      threadId: thread.id,
      kind: 'tool',
      state: 'complete',
      text: '',
      seq,
      tool: { name: 'bash', arguments: {} },
    })),
  ];
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>();
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={held}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    const span = container.querySelector('.work-block')!;
    expect(span.getAttribute('data-scroll-items')).toBe('think call-3 call-4');
    expect(fetchRange).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('reads a span again when a refold grows it past what was read', async () => {
  const thread = makeThread();
  const row = (through: number, logSeq: number) => ({
    seq: logSeq,
    tbl: 'turns',
    key: JSON.stringify([thread.id, 1]),
    row: {
      thread_id: thread.id,
      seq: 1,
      through: through + 1,
      items: through + 1,
      shown: 2,
      body: {
        entries: [
          { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
          { kind: 'work', id: 'w1', seq: 2, through, events: through - 1, unfinished: 0 },
          { kind: 'assistant', id: 'done', seq: through + 1, state: 'complete', text: 'Done' },
        ],
      },
    },
  });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull' ? { entries: [row(10, 1)], before: null, related: [] } : null,
  );
  const call = (seq: number): Item => ({
    id: `call-${seq}`,
    threadId: thread.id,
    kind: 'tool',
    state: 'complete',
    text: '',
    seq,
    tool: { name: 'bash', arguments: { command: `step ${seq}` } },
  });
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async (_, range) => {
      const { from, through } = range as { from: number; through: number };
      const items: Item[] = [];
      for (let seq = from; seq <= through; seq++) items.push(call(seq));
      return { threadId: thread.id, items, before: null };
    },
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    const span = container.querySelector<HTMLDetailsElement>('.work-block')!;
    await act(async () => {
      span.open = true;
      span.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {});
    expect(fetchRange).toHaveBeenLastCalledWith(thread.id, { from: 2, through: 10 });
    await act(async () => rowsStore.apply({ entries: [row(11, 2)], through: 0 }));
    await act(async () => {});
    expect(fetchRange).toHaveBeenLastCalledWith(thread.id, { from: 2, through: 11 });
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('reads a created plan whole when its row holds the card cut', async () => {
  const thread = makeThread();
  const output = JSON.stringify({ id: 'p', title: 'Plan', summary: 's'.repeat(2000) });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 7]),
              row: {
                thread_id: thread.id,
                seq: 7,
                through: 7,
                items: 1,
                shown: 1,
                body: {
                  entries: [
                    {
                      kind: 'tool',
                      id: 'plan',
                      seq: 7,
                      state: 'complete',
                      text: '',
                      tool: { name: 'create_plan', arguments: {}, output: output.slice(0, 1024) },
                    },
                  ],
                },
              },
            },
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async () => ({
      threadId: thread.id,
      items: [
        {
          id: 'plan',
          threadId: thread.id,
          kind: 'tool',
          state: 'complete',
          text: '',
          seq: 7,
          tool: { name: 'create_plan', arguments: {}, output },
        },
      ],
      before: null,
    }),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(fetchRange.mock.calls).toEqual([[thread.id, { item: 'plan' }]]);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('reads a running reply whole when the window holds no copy of it', async () => {
  const thread = { ...makeThread(), status: 'running' as const };
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 1]),
              row: {
                thread_id: thread.id,
                seq: 1,
                through: 2,
                items: 2,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
                    { kind: 'assistant', id: 'streaming', seq: 2, state: 'running', text: '' },
                  ],
                },
              },
            },
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async () => ({
      threadId: thread.id,
      items: [
        {
          id: 'streaming',
          threadId: thread.id,
          kind: 'assistant',
          state: 'running',
          text: 'Halfway through the answer',
          seq: 2,
        },
      ],
      before: null,
    }),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(fetchRange.mock.calls).toEqual([[thread.id, { item: 'streaming' }]]);
    expect(container.textContent).toContain('Halfway through the answer');
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('shows a pending approval older than the rows read', async () => {
  const thread = makeThread();
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 50]),
              row: {
                thread_id: thread.id,
                seq: 50,
                through: 51,
                items: 2,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'ask', seq: 50, state: 'complete', text: 'Go' },
                    { kind: 'assistant', id: 'done', seq: 51, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: 50,
          related: [],
        }
      : null,
  );
  const approval: Item = {
    id: 'approve-old',
    threadId: thread.id,
    kind: 'approval',
    state: 'pending',
    text: 'bash\n{"command":"ls"}',
    seq: 3,
    request: { id: 'request-old', question: false },
  };
  const transcripts = createTranscriptCache(vi.fn());
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[approval]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(container.querySelector('.approval-panel')).not.toBeNull();
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('reads the rows back to a running call older than them when Jump asks for it', async () => {
  const thread = { ...makeThread(), status: 'running' as const, runningTools: ['old-call'] };
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'pull') return null;
    const before = (args as { args: { before?: number } }).args.before;
    return before === undefined
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 50]),
              row: {
                thread_id: thread.id,
                seq: 50,
                through: 51,
                items: 2,
                shown: 2,
                body: {
                  entries: [
                    {
                      kind: 'user',
                      id: 'ask',
                      seq: 50,
                      state: 'complete',
                      text: 'Go',
                      at: '2026-01-01T00:00:00Z',
                    },
                    { kind: 'assistant', id: 'done', seq: 51, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: 50,
          related: [],
        }
      : { entries: [], before: null, related: [] };
  });
  const call: Item = {
    id: 'old-call',
    threadId: thread.id,
    kind: 'tool',
    state: 'running',
    text: '',
    seq: 3,
    tool: { name: 'bash', arguments: {} },
  };
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('CSS', { escape: (value: string) => value, supports: () => false });
  const fetchRange = vi.fn<(threadId: string, range: TranscriptRange) => Promise<TranscriptPage>>(
    async () => ({ threadId: thread.id, items: [call], before: null }),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[call]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    expect(container.querySelector('.work-block')).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>('.running-count')!.click());
    const jump = [...document.querySelectorAll<HTMLButtonElement>('.running-row button')].find(
      (button) => button.textContent === 'Jump',
    )!;
    await act(async () => jump.click());
    await act(async () => {});
    expect(fetchRange).toHaveBeenCalledWith(thread.id, { item: 'old-call' });
    expect(
      vi
        .mocked(invoke)
        .mock.calls.some(
          ([command, args]) =>
            command === 'pull' && (args as { args: { before?: number } }).args.before === 50,
        ),
    ).toBe(true);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('reads an open span again when a reread voids its read in flight', async () => {
  const thread = makeThread();
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'pull'
      ? {
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 1]),
              row: {
                thread_id: thread.id,
                seq: 1,
                through: 11,
                items: 11,
                shown: 2,
                body: {
                  entries: [
                    { kind: 'user', id: 'ask', seq: 1, state: 'complete', text: 'Go' },
                    { kind: 'work', id: 'w', seq: 2, through: 10, events: 9, unfinished: 0 },
                    { kind: 'assistant', id: 'done', seq: 11, state: 'complete', text: 'Done' },
                  ],
                },
              },
            },
          ],
          before: null,
          related: [],
        }
      : null,
  );
  const reads: ((page: { threadId: string; items: Item[]; before: null }) => void)[] = [];
  const fetchRange = vi.fn(
    () =>
      new Promise<{ threadId: string; items: Item[]; before: null }>((done) => reads.push(done)),
  );
  const transcripts = createTranscriptCache(
    vi.fn(),
    undefined,
    () => false,
    () => false,
    fetchRange,
  );
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {});
    const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
    await act(async () => {
      span.open = true;
      span.dispatchEvent(new Event('toggle'));
    });
    expect(fetchRange).toHaveBeenCalledTimes(1);
    await act(async () => transcripts.reread([thread.id]));
    expect(fetchRange).toHaveBeenCalledTimes(2);
  } finally {
    await act(async () => root.render(null));
    resetTurnPaging();
  }
});

it('does not page through a peer-only thread when no human reply exists', async () => {
  const thread = makeThread();
  const fetch = vi.fn(async (threadId: string) => ({
    threadId,
    items: history(threadId, 1),
    before: 100,
    latestReplyId: null,
  }));
  const transcripts = createTranscriptCache(fetch);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => thread)}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
        revealLatest
      />,
    ),
  );
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(container.querySelector('.search-revealed')).toBeNull();
});

it.each(['idle', 'running', 'waiting', 'delegating', 'failed', 'disconnected', 'killed'] as const)(
  'offers Stop only during a turn, and Stop ends the turn while %s',
  async (status) => {
    const thread = { ...makeThread(), status };
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items: [],
      before: null,
    }));
    await transcripts.ensure(thread.id);
    await act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          fork={fork}
          config={defaultConfig}
          openPalette={openPalette}
        />,
      ),
    );
    const stop = container.querySelector<HTMLButtonElement>('button[aria-label="Stop"]');
    if (!['running', 'waiting', 'delegating'].includes(status)) {
      expect(stop).toBeNull();
      return;
    }
    expect(stop?.disabled).toBe(false);
    await act(async () => stop!.click());
    expect(appAction).toHaveBeenCalledWith({ action: 'stop', id: thread.id });
    expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'kill_thread' }));
  },
);

it("shows the messages the host holds for the turn, and only the user's", async () => {
  const thread = { ...makeThread(), status: 'running' as const };
  const item: Item = {
    id: crypto.randomUUID(),
    threadId: thread.id,
    kind: 'user',
    state: 'complete',
    text: 'Look at the tests first',
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const held: QueuedMessage = {
    id: item.id,
    threadId: thread.id,
    prompt: item.text,
    skills: [],
    attachments: [],
    state: 'queued',
    steer: true,
  };
  const internal: QueuedMessage[] = [
    { ...held, id: crypto.randomUUID(), prompt: 'From a peer', from: 'peer' },
    { ...held, id: crypto.randomUUID(), prompt: 'Heartbeat', scheduled: true },
  ];
  const render = (messages: QueuedMessage[]) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={messages}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={defaultConfig}
          openPalette={openPalette}
        />,
      ),
    );
  await render([held, ...internal]);
  const rows = [...container.querySelectorAll('.pending-submission')];
  expect(rows.map((row) => row.textContent)).toEqual([expect.stringContaining(item.text)]);
  expect(rows[0].querySelector('.delivery-mark')?.getAttribute('data-receipt')).toBe('received');
  expect(container.querySelector('[aria-label="Queued messages"]')).toBeNull();
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item }));
  await render(internal);
  expect(container.querySelectorAll('.messages .message.user')).toHaveLength(1);
  expect(container.querySelector('.pending-submission')).toBeNull();
});

it('keeps a message the transcript holds above its reply while the queue still lists it', async () => {
  const thread = { ...makeThread(), status: 'running' as const };
  let seq = 0;
  const item = (kind: 'user' | 'assistant', text: string): Item => ({
    id: crypto.randomUUID(),
    threadId: thread.id,
    kind,
    state: 'complete',
    text,
    seq: ++seq,
    ...(kind === 'assistant' ? { reply: true } : {}),
  });
  const asked = item('user', 'First question');
  const answered = item('assistant', 'First answer');
  const sent = item('user', 'Second question');
  const reply = item('assistant', 'Second answer');
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [asked, answered],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const held: QueuedMessage = {
    id: sent.id,
    threadId: thread.id,
    prompt: sent.text,
    skills: [],
    attachments: [],
    state: 'sending',
    steer: true,
  };
  const render = (messages: QueuedMessage[]) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={messages}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={defaultConfig}
          openPalette={openPalette}
        />,
      ),
    );
  await render([held]);
  expect(container.querySelector('.pending-submission')?.textContent).toContain(sent.text);
  // The host took the message and answered it. The window's copy of its
  // queue comes later, as a linked host's does.
  await act(async () => {
    transcripts.apply({ kind: 'item', threadId: thread.id, item: sent });
    transcripts.apply({ kind: 'item', threadId: thread.id, item: reply });
  });
  const shown = () => {
    const text = container.querySelector('.messages')!.textContent ?? '';
    return [asked, answered, sent, reply].map((each) => text.split(each.text).length - 1);
  };
  const order = () => {
    const text = container.querySelector('.messages')!.textContent ?? '';
    return [asked, answered, sent, reply].map((each) => text.indexOf(each.text));
  };
  const inOrder = () => {
    const at = order();
    return at.every((position, index) => index === 0 || position > at[index - 1]);
  };
  expect(shown()).toEqual([1, 1, 1, 1]);
  expect(inOrder()).toBe(true);
  expect(container.querySelector('.pending-submission')).toBeNull();
  await render([]);
  expect(shown()).toEqual([1, 1, 1, 1]);
  expect(inOrder()).toBe(true);
});

it.each([false, true])(
  'steers Enter on a working thread, with or without the modifier (modifier: %s)',
  async (modifier) => {
    const thread = { ...makeThread(), status: 'running' as const };
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items: [],
      before: null,
    }));
    await transcripts.ensure(thread.id);
    await act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={defaultConfig}
          openPalette={openPalette}
        />,
      ),
    );
    await type('Look at the tests first');
    await act(async () => {
      container.querySelector('[aria-label="Message"]')!.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'Enter',
          metaKey: modifier,
          ctrlKey: modifier,
          bubbles: true,
        }),
      );
    });
    const sent = vi.mocked(invoke).mock.calls.find(([command]) => command === 'compose_send');
    expect((sent![1] as { message: object }).message).toMatchObject({
      prompt: 'Look at the tests first',
      delivery: 'steer',
    });
    expect(container.querySelector('textarea')!.value).toBe('');
    expect(container.querySelector('.pending-submission')?.textContent).toContain(
      'Look at the tests first',
    );
    expect(container.querySelector('button.send')?.getAttribute('aria-label')).toBe('Send');
    expect(fail).not.toHaveBeenCalled();
  },
);

it('opens context usage from stats without fetching older history or rerendering the transcript', async () => {
  const thread = makeThread();
  const fetchPage = vi.fn(async () => ({
    threadId: thread.id,
    // What it counts (fetches, regroupings, Markdown renders) does not
    // depend on how long the history is; 40 turns render in a sixth of the
    // time 300 take.
    items: history(thread.id, 40),
    before: 1,
  }));
  const transcripts = createTranscriptCache(fetchPage);
  await transcripts.ensure(thread.id);
  const details: ThreadDetails = {
    thread,
    workspaces: [],
    artifacts: [],
    milestones: [],
    prs: [],
    journal: [],
    stats: {
      usage: { used: 595000, window: 1000000 },
      context: {
        system: 3900,
        tools: 8500,
        projectDocs: 9700,
        skills: 7500,
        summary: 408000,
        conversation: 157000,
      },
      compactions: 42,
      commands: 0,
      skillsRead: [],
      head: null,
      edits: 0,
      added: 0,
      removed: 0,
      files: [],
    },
  };
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        details={details}
        detailsError=""
        save={vi.fn(async () => thread)}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
      />,
    ),
  );
  resetMeasurements();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[aria-label="Context used"]')!.click(),
  );
  const panel = container.querySelector('[aria-label="Context usage"]')!;
  expect(panel.textContent).toContain('Compacted history');
  expect(
    [...panel.querySelectorAll('li')]
      .find((row) => row.textContent?.startsWith('Compactions:'))
      ?.querySelector('.tokens')?.textContent,
  ).toBe('42');
  expect(fetchPage).toHaveBeenCalledTimes(1);
  expect(measurements().grouping).toBe(0);
  expect(measurements().markdownRenders).toBe(0);
  expect(measurements().markdownMounts).toBe(0);
  // Typing with the panel open: any keystroke would show a fetch or a regrouping.
  for (let index = 1; index <= 5; index++) await type('x'.repeat(index));
  expect(fetchPage).toHaveBeenCalledTimes(1);
  expect(measurements().grouping).toBe(0);
  expect(measurements().markdownRenders).toBe(0);
});

function resetMeasurements() {
  durations.length = 0;
  markdown.renders = 0;
  markdown.mounts = 0;
  vi.mocked(groupWork).mockClear();
}

function measurements() {
  const sorted = [...durations].sort((a, b) => a - b);
  return {
    commits: sorted.length,
    medianMs: Number((sorted[Math.floor(sorted.length / 2)] ?? 0).toFixed(3)),
    p95Ms: Number((sorted[Math.ceil(sorted.length * 0.95) - 1] ?? 0).toFixed(3)),
    grouping: vi.mocked(groupWork).mock.calls.length,
    markdownRenders: markdown.renders,
    markdownMounts: markdown.mounts,
  };
}

async function type(value: string) {
  const input = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input,
      value,
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(input.value).toBe(value);
}

it.each(['idle', 'running'] as const)(
  'keeps typing and skill completion independent of a large %s transcript after metadata refreshes',
  async (status) => {
    const thread = { ...makeThread(), status };
    const items = history(thread.id, 300);
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items,
      before: null,
    }));
    await transcripts.ensure(thread.id);
    const save = vi.fn(async () => thread);
    const render = (current: Thread) =>
      act(async () =>
        root.render(
          <Profiler id="chat" onRender={profile}>
            <ThreadChat
              thread={current}
              transcripts={transcripts}
              controlItems={[]}
              queued={[]}
              detailsError=""
              save={save}
              fail={fail}
              fork={fork}
              config={defaultConfig}
              openPalette={openPalette}
            />
          </Profiler>,
        ),
      );
    await render(thread);
    expect(container.querySelectorAll('.message.assistant')).toHaveLength(300);
    resetMeasurements();
    for (let index = 1; index <= 20; index++) await type('x'.repeat(index));
    const typing = measurements();
    resetMeasurements();
    await render({ ...thread, title: 'Updated title', unread: true, runningTools: [] });
    const metadata = measurements();
    resetMeasurements();
    for (let index = 21; index <= 40; index++) await type('x'.repeat(index));
    const afterMetadata = measurements();
    console.info('thread-chat typing (1200 items, mocked Markdown)', {
      status,
      typing,
      metadata,
      afterMetadata,
    });
    expect(typing.commits).toBe(20);
    expect(afterMetadata.commits).toBe(20);
    expect(typing.grouping).toBe(0);
    expect(typing.markdownRenders).toBe(0);
    expect(typing.markdownMounts).toBe(0);
    expect(metadata.grouping).toBe(0);
    expect(metadata.markdownRenders).toBe(0);
    expect(afterMetadata.grouping).toBe(0);
    expect(afterMetadata.markdownRenders).toBe(0);
    expect(afterMetadata.markdownMounts).toBe(0);

    resetMeasurements();
    await act(async () => vi.advanceTimersByTime(1000));
    expect(measurements().commits).toBe(status === 'running' ? 1 : 0);
    expect(groupWork).not.toHaveBeenCalled();
    expect(markdown.renders).toBe(0);

    await type('/rev');
    expect(container.querySelector('[role="option"]')?.textContent).toContain('/review');
    await act(async () => {
      container
        .querySelector('textarea')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
    });
    expect(container.querySelector('textarea')!.value).toBe('/review ');
    expect(container.querySelector('[role="listbox"]')).toBeNull();
    expect(groupWork).not.toHaveBeenCalled();
    await act(async () => container.querySelector<HTMLButtonElement>('.fork-message')!.click());
    expect(fork).toHaveBeenCalledWith(
      thread.id,
      'user-0',
      container.querySelector('.fork-message'),
    );
    expect(fail).not.toHaveBeenCalled();
  },
  30_000,
);

it('renders streamed items immediately without losing the draft or rebuilding history on the next key', async () => {
  const thread = { ...makeThread(), status: 'running' as const };
  const items = history(thread.id, 50);
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items,
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const save = vi.fn(async () => thread);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={save}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
      />,
    ),
  );
  await type('Keep this draft');
  const item: Item = {
    threadId: thread.id,
    id: 'stream',
    seq: 201,
    kind: 'assistant',
    state: 'running',
    text: 'First chunk',
  };
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item }));
  expect(container.querySelector('[data-item-id="stream"]')?.textContent).toContain('First chunk');
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: { ...item, text: 'First chunk plus next chunk' },
    }),
  );
  expect(container.querySelector('[data-item-id="stream"]')?.textContent).toContain(
    'First chunk plus next chunk',
  );
  expect(container.querySelector('textarea')!.value).toBe('Keep this draft');
  resetMeasurements();
  await type('Keep this draft!');
  expect(groupWork).not.toHaveBeenCalled();
  expect(markdown.renders).toBe(0);
  expect(markdown.mounts).toBe(0);
  expect(fail).not.toHaveBeenCalled();
});

it('caps automatic saved-anchor paging on long histories while keeping explicit reveal uncapped', async () => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const pageItems = (threadId: string, start: number, count: number): Item[] =>
    Array.from({ length: count }, (_, offset) => ({
      id: `item-${start + offset}`,
      seq: start + offset,
      threadId,
      kind: 'assistant' as const,
      state: 'complete' as const,
      text: `Message ${start + offset}`,
      at: '2026-10-02T14:00:00Z',
    }));

  const savedThread = {
    ...makeThread(),
    scroll: 200,
    scrollAnchor: { id: 'item-50', offset: 10 },
  };
  const fetchSaved = vi.fn(async (threadId: string, before?: number) => {
    const end = before ?? 1000;
    const start = Math.max(0, end - 100);
    return {
      threadId,
      items: pageItems(threadId, start, end - start),
      before: start > 0 ? start : null,
    };
  });
  const savedCache = createTranscriptCache(fetchSaved);
  const saveSaved = vi.fn(async () => savedThread);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={savedThread}
        transcripts={savedCache}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={saveSaved}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
      />,
    ),
  );
  // Stops once MAX_AUTO_LOAD_ITEMS (500) are loaded instead of paging all 1000 items.
  expect(fetchSaved).toHaveBeenCalledTimes(5);
  expect(savedCache.get(savedThread.id).items).toHaveLength(500);
  // Flushing while capped does not overwrite the unresolved saved bookmark with null.
  await flushDrafts(savedThread.id);
  expect(saveSaved).not.toHaveBeenCalled();

  // Clicking "Continue restoring" resumes paging past the cap until the saved anchor loads.
  const continueButton = [
    ...container.querySelectorAll<HTMLButtonElement>('.anchor-capped button'),
  ].find((button) => button.textContent === 'Continue restoring');
  expect(continueButton).toBeDefined();
  await act(async () => {
    continueButton!.click();
  });
  await vi.waitFor(() =>
    expect(savedCache.get(savedThread.id).items.some((item) => item.id === 'item-50')).toBe(true),
  );
  expect(container.querySelector('.anchor-capped')).toBeNull();

  const revealThread = makeThread();
  const fetchReveal = vi.fn(async (threadId: string, before?: number) => {
    const end = before ?? 800;
    const start = Math.max(0, end - 100);
    return {
      threadId,
      items: pageItems(threadId, start, end - start),
      before: start > 0 ? start : null,
    };
  });
  const revealCache = createTranscriptCache(fetchReveal);
  await act(async () =>
    root.render(
      <ThreadChat
        key={revealThread.id}
        thread={revealThread}
        transcripts={revealCache}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => revealThread)}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
        reveal="item-150"
      />,
    ),
  );
  // Explicit search/jump reveal continues paging past 500 to reach item-150.
  expect(fetchReveal).toHaveBeenCalledTimes(7);
  expect(revealCache.get(revealThread.id).items.some((item) => item.id === 'item-150')).toBe(true);
});

it('keeps explicit off-page jumps working after dismissing a capped saved position', async () => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const pageItems = (threadId: string, start: number, count: number): Item[] =>
    Array.from({ length: count }, (_, offset) => ({
      id: `item-${start + offset}`,
      seq: start + offset,
      threadId,
      kind: 'assistant' as const,
      state: 'complete' as const,
      text: `Message ${start + offset}`,
      at: '2026-10-02T14:00:00Z',
    }));

  const dismissedThread = {
    ...makeThread(),
    scroll: 200,
    scrollAnchor: { id: 'item-50', offset: 10 },
  };
  const fetchDismissed = vi.fn(async (threadId: string, before?: number) => {
    const end = before ?? 1000;
    const start = Math.max(0, end - 100);
    const items = pageItems(threadId, start, end - start).map((entry) =>
      entry.id === 'item-999'
        ? {
            ...entry,
            answers: 'item-150',
            text: 'Answer to an older question',
          }
        : entry,
    );
    return { threadId, items, before: start > 0 ? start : null };
  });
  const dismissedCache = createTranscriptCache(fetchDismissed);
  const saveDismissed = vi.fn(async () => dismissedThread);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={dismissedThread}
        transcripts={dismissedCache}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={saveDismissed}
        fail={fail}
        fork={fork}
        config={defaultConfig}
        openPalette={openPalette}
      />,
    ),
  );
  expect(fetchDismissed).toHaveBeenCalledTimes(5);
  const stayButton = [
    ...container.querySelectorAll<HTMLButtonElement>('.anchor-capped button'),
  ].find((button) => button.textContent === 'Stay at latest');
  expect(stayButton).toBeDefined();
  await act(async () => {
    stayButton!.click();
  });
  expect(container.querySelector('.anchor-capped')).toBeNull();
  await flushDrafts(dismissedThread.id);
  expect(saveDismissed).toHaveBeenCalledWith(
    expect.objectContaining({ id: dismissedThread.id, scroll: 0, scrollAnchor: null }),
  );

  // Following an off-page "Show question" link still pages back past 500 to load item-150.
  const showQuestion = container.querySelector<HTMLButtonElement>('button.answer-quote');
  expect(showQuestion).not.toBeNull();
  await act(async () => {
    showQuestion!.click();
  });
  await vi.waitFor(() =>
    expect(
      dismissedCache.get(dismissedThread.id).items.some((item) => item.id === 'item-150'),
    ).toBe(true),
  );
});

it('updates expanded collapsed-span markdown when the thread workspace changes', async () => {
  const thread = { ...makeThread(), cwd: '/repo-one' };
  const items: Item[] = [
    {
      id: 'bg-1',
      seq: 1,
      threadId: thread.id,
      kind: 'assistant',
      display: 'background',
      state: 'complete',
      text: 'Background update',
      at: '2026-10-02T14:00:00Z',
    },
    {
      id: 'reply-1',
      seq: 2,
      threadId: thread.id,
      kind: 'assistant',
      state: 'complete',
      text: 'Final reply',
      at: '2026-10-02T14:00:05Z',
    },
  ];
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items,
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const save = vi.fn(async () => thread);
  const renderChat = async (current: Thread) => {
    await act(async () =>
      root.render(
        <ThreadChat
          thread={current}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={save}
          fail={fail}
          fork={fork}
          config={defaultConfig}
          openPalette={openPalette}
        />,
      ),
    );
  };
  await renderChat(thread);

  const details = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  await act(async () => {
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  expect(container.querySelector('[data-item-id="bg-1"] p')?.getAttribute('data-cwd')).toBe(
    '/repo-one',
  );

  await renderChat({ ...thread, cwd: '/repo-two' });
  expect(container.querySelector('[data-item-id="bg-1"] p')?.getAttribute('data-cwd')).toBe(
    '/repo-two',
  );
});

it('keeps a delegate thread report above the composer across a switch away and back', async () => {
  setReportOverComposer(true);
  try {
    const thread = { ...makeThread(), delegate: true };
    const reportItem: Item = {
      id: 'report-1',
      seq: 1,
      threadId: thread.id,
      kind: 'assistant',
      reply: true,
      state: 'complete',
      text: 'Chief status report',
      at: '2026-10-02T14:00:00Z',
    };
    const workItems: Item[] = Array.from({ length: 160 }, (_, offset) => ({
      id: `work-${offset + 2}`,
      seq: offset + 2,
      threadId: thread.id,
      kind: 'assistant',
      display: 'background',
      state: 'complete',
      text: `Work ${offset + 2}`,
      at: '2026-10-02T14:01:00Z',
    }));
    const all = [reportItem, ...workItems];
    const fetchPage = vi.fn(async (_threadId: string, before?: number) => {
      if (before === undefined) {
        // Initial load fits on one page, so the server omits `latestReplyId`.
        return { threadId: thread.id, items: [reportItem], before: null };
      }
      const older = all.filter((entry) => (entry.seq ?? 0) < before);
      return { threadId: thread.id, items: older, before: null };
    });
    const transcripts = createTranscriptCache(fetchPage);
    const save = vi.fn(async () => thread);
    const renderChat = async () =>
      act(async () =>
        root.render(
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={save}
            fail={fail}
            fork={fork}
            config={defaultConfig}
            openPalette={openPalette}
          />,
        ),
      );

    await renderChat();
    expect(container.querySelector('.report-card')?.textContent).toContain('Chief status report');

    // 160 background items stream in while the thread is open.
    await act(async () => {
      transcripts.applyRows({
        items: workItems,
        deletedItems: [],
        deletedThreads: [],
        threads: [],
        queued: [],
        events: [],
        touched: new Map(),
      });
    });

    // Switch away (unmount ThreadChat): the idle cache keeps everything it loaded.
    await act(async () => root.render(null));
    await act(async () => {
      await Promise.resolve();
    });
    expect(transcripts.get(thread.id).items).toHaveLength(161);

    // Returning renders the report from the cache, with no read.
    await renderChat();
    expect(container.querySelector('.report-card')?.textContent).toContain('Chief status report');
    expect(fetchPage).toHaveBeenCalledTimes(1);
  } finally {
    setReportOverComposer(false);
  }
});
