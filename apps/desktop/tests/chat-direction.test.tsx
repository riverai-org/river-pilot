// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ChatTextDirection, type ChatDirectionMode } from '../src/chatTypography';
import { attachmentLink } from '../src/attachmentReferences';
import { CHIP_PAD, THUMBNAIL_ROOM, mentionToken } from '../src/threadMentions';
import { MentionTextarea } from '../src/MentionTextarea';
import { AfterTurnRow } from '../src/AfterTurnRow';
import { DecisionBrief } from '../src/DecisionBrief';
import { DecisionDock } from '../src/DecisionDock';
import { FileHost, Files } from '../src/hooks';
import { Markdown } from '../src/Markdown';
import { NewThreadBar } from '../src/NewThreadBar';
import { PeerMessage } from '../src/PeerMessage';
import { PlanTasks } from '../src/PlanTasks';
import { QuestionCard } from '../src/QuestionCard';
import { UserMessage } from '../src/ThreadChat';
import type { PeerRow } from '../src/peerRows';
import type { Item, NeedsHuman } from '../src/types';

vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => ({})),
}));

let container: HTMLDivElement;
let root: Root;
const style = document.createElement('style');
const fail = vi.fn();
const stylesheet = ['src/style.css', 'src/decisionDock.css', 'src/task-lists.css', 'src/sortie.css']
  .map((file) => readFileSync(resolve(process.cwd(), file), 'utf8'))
  .join('\n');
const mixed =
  'سلام، لطفاً https://example.com/path?a=1 را ببین.\n\n```text\nconst answer = 42;\n```';
const item: Item = {
  id: 'mixed',
  threadId: 'thread',
  kind: 'user',
  state: 'complete',
  text: mixed,
};

beforeEach(() => {
  style.textContent = stylesheet;
  document.head.append(style);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const stored = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => stored.set(key, value),
    removeItem: (key: string) => stored.delete(key),
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  delete document.documentElement.dataset.palette;
  container.remove();
  style.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it.each(['ltr', 'auto', 'rtl'] as const satisfies readonly ChatDirectionMode[])(
  'applies %s to prose and inputs while keeping bubbles and code isolated',
  async (direction) => {
    const expectedDir = direction === 'ltr' ? null : direction;
    await act(async () =>
      root.render(
        <ChatTextDirection value={direction}>
          <UserMessage item={item} fail={fail} />
          <MentionTextarea aria-label="Message" value={mixed} onChange={() => {}} />
        </ChatTextDirection>,
      ),
    );
    const user = container.querySelector<HTMLElement>('.message.user')!;
    // Message article stays LTR so sent bubbles always align right without mirroring chrome.
    expect(user.getAttribute('dir')).toBeNull();
    expect(getComputedStyle(user).alignItems).toBe('flex-end');
    expect(user.querySelector('.user-text')?.getAttribute('dir')).toBe(expectedDir);

    const textarea = container.querySelector<HTMLTextAreaElement>('.mention-input textarea')!;
    const overlay = container.querySelector<HTMLElement>('.mention-overlay')!;
    expect(textarea.getAttribute('dir')).toBe(expectedDir);
    expect(overlay.getAttribute('dir')).toBe(expectedDir);
    if (direction === 'auto') {
      expect(getComputedStyle(textarea).getPropertyValue('unicode-bidi')).toBe('plaintext');
      expect(getComputedStyle(overlay).getPropertyValue('unicode-bidi')).toBe('plaintext');
    }

    const pre = container.querySelector<HTMLElement>('pre')!;
    const codeBlock = pre.parentElement!;
    const code = pre.querySelector('code')!;
    if (direction === 'ltr') {
      expect(codeBlock.getAttribute('dir')).toBeNull();
      expect(code.getAttribute('dir')).toBeNull();
    } else {
      expect(codeBlock.getAttribute('dir')).toBe('ltr');
      expect(code.getAttribute('dir')).toBe('ltr');
      expect(getComputedStyle(code).direction).toBe('ltr');
    }
    expect(pre.textContent).toContain('const answer = 42;');
    expect(container.textContent).toContain('https://example.com/path?a=1');
  },
);

it('switches existing prose live without reversing application chrome', async () => {
  await act(async () =>
    root.render(
      <ChatTextDirection value="ltr">
        <UserMessage item={item} fail={fail} />
        <MentionTextarea aria-label="Message" value={mixed} onChange={() => {}} />
      </ChatTextDirection>,
    ),
  );
  expect(document.documentElement.dir).toBe('');
  expect(container.querySelector('.message.user .user-text')?.getAttribute('dir')).toBeNull();
  await act(async () =>
    root.render(
      <ChatTextDirection value="rtl">
        <UserMessage item={item} fail={fail} />
        <MentionTextarea aria-label="Message" value={mixed} onChange={() => {}} />
      </ChatTextDirection>,
    ),
  );
  expect(container.querySelector('.message.user')?.getAttribute('dir')).toBeNull();
  expect(container.querySelector('.message.user .user-text')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.mention-input textarea')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.mention-overlay')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('code')?.getAttribute('dir')).toBe('ltr');
  expect(container.querySelector('a')?.getAttribute('dir')).toBe('auto');
  expect(document.documentElement.dir).toBe('');
});

it('keeps incoming peer bubbles on the left while applying direction to peer prose', async () => {
  const peerItem: Item = {
    id: 'peer-1',
    threadId: 'thread',
    kind: 'peer',
    from: 'worker-1',
    state: 'complete',
    text: 'سلام از ترد همکار',
  };
  const row: PeerRow = {
    kind: 'peers',
    id: 'peer-row-1',
    from: 'worker-1',
    shown: peerItem,
    items: [peerItem],
  };
  await act(async () =>
    root.render(
      <ChatTextDirection value="rtl">
        <UserMessage item={peerItem} fail={fail} />
        <PeerMessage row={row} defaultExpanded fail={fail} />
      </ChatTextDirection>,
    ),
  );
  const peers = container.querySelectorAll<HTMLElement>('.message.peer');
  expect(peers).toHaveLength(2);
  for (const peer of peers) {
    expect(peer.getAttribute('dir')).toBeNull();
    expect(getComputedStyle(peer).alignItems).toBe('flex-start');
  }
  expect(peers[0].querySelector('.user-text')?.getAttribute('dir')).toBe('rtl');
});

it('keeps mention overlay marks aligned with plain textarea bidi, tracks left RTL scrollbars, and anchors thumbnails to their reserved room', async () => {
  const picA = attachmentLink('english.png', `/state/attachments/${'a'.repeat(64)}.png`);
  const picB = attachmentLink('persian.png', `/state/attachments/${'c'.repeat(64)}.png`);
  const value = [
    `Check ${picA} and ${mentionToken({ id: 'chief-of-staff', title: 'Chief of Staff' })}`,
    `بررسی ${picB}`,
  ].join('\n');
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage: async () => ({ url: 'data:image/png,' }) }}>
        <ChatTextDirection value="rtl">
          <MentionTextarea aria-label="Message" value={value} onChange={() => {}} />
        </ChatTextDirection>
      </Files.Provider>,
    ),
  );
  const chips = container.querySelectorAll<HTMLElement>('.mention-overlay .composer-mention');
  expect(chips).toHaveLength(3);
  // Overlay marks must not force direction:ltr independently of <textarea> or highlights drift.
  for (const chip of chips) {
    expect(chip.getAttribute('dir')).toBeNull();
    expect(getComputedStyle(chip).direction).not.toBe('ltr');
  }

  // Simulate a classic left-side scrollbar under RTL (clientLeft = borderLeft + 15px scrollbar).
  const textarea = container.querySelector<HTMLTextAreaElement>('.mention-input textarea')!;
  const overlay = container.querySelector<HTMLElement>('.mention-overlay')!;
  Object.defineProperty(textarea, 'clientLeft', { value: 15, configurable: true });
  Object.defineProperty(textarea, 'clientWidth', { value: 300, configurable: true });
  Object.defineProperty(textarea, 'offsetWidth', { value: 315, configurable: true });
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage: async () => ({ url: 'data:image/png,' }) }}>
        <ChatTextDirection value="auto">
          <MentionTextarea aria-label="Message" value={value} onChange={() => {}} />
        </ChatTextDirection>
      </Files.Provider>,
    ),
  );
  expect(overlay.style.marginLeft).toBe('15px');
  expect(overlay.style.marginRight).toBe('0px');

  // Thumbnails anchor directly inside the THUMBNAIL_ROOM slot without altering overlay text or forcing chip direction.
  const attachments = container.querySelectorAll<HTMLElement>('.composer-attachment');
  expect(attachments).toHaveLength(2);
  expect(attachments[0].textContent).toBe(`${CHIP_PAD}${THUMBNAIL_ROOM}english.png${CHIP_PAD}`);
  expect(attachments[1].textContent).toBe(`${CHIP_PAD}${THUMBNAIL_ROOM}persian.png${CHIP_PAD}`);
  for (const chip of attachments) {
    const slot = chip.querySelector<HTMLElement>('.composer-chip-thumbnail-slot')!;
    expect(slot.textContent).toBe(THUMBNAIL_ROOM);
    expect(getComputedStyle(slot).position).toBe('relative');
    await expect.poll(() => slot.querySelector('.composer-chip-thumbnail')).not.toBeNull();
    const thumb = slot.querySelector<HTMLElement>('.composer-chip-thumbnail')!;
    expect(getComputedStyle(thumb).left).toBe('50%');
    expect(chip.getAttribute('data-chip-dir')).toBeNull();
  }
});

it('keeps file links LTR while letting prose web links follow their own script with isolation', async () => {
  const text =
    'بررسی [src/main.rs](src/main.rs#L1) و [PR #123](https://github.com/riverai-org/river-pilot/pull/123) و [مستندات API](https://example.com/docs) و https://example.com/raw';
  const attachment = {
    path: `/state/attachments/${'b'.repeat(64)}.rs`,
    name: 'draft.rs',
    mediaType: 'text/rust',
  };
  await act(async () =>
    root.render(
      <ChatTextDirection value="rtl">
        <Files.Provider
          value={{ local: true, readImage: async () => ({ url: 'data:image/png,' }) }}
        >
          <FileHost value="remote">
            <UserMessage item={{ ...item, text, attachments: [attachment] }} fail={fail} />
          </FileHost>
        </Files.Provider>
      </ChatTextDirection>,
    ),
  );
  const byText = (label: string) =>
    [...container.querySelectorAll<HTMLAnchorElement>('.markdown a')].find(
      (link) => link.textContent === label,
    )!;

  expect(byText('src/main.rs').getAttribute('dir')).toBe('ltr');
  expect(byText('PR #123').getAttribute('dir')).toBe('auto');
  expect(byText('https://example.com/raw').getAttribute('dir')).toBe('auto');
  expect(byText('مستندات API').getAttribute('dir')).toBe('auto');
  expect(getComputedStyle(byText('مستندات API')).getPropertyValue('unicode-bidi')).toBe('isolate');

  const attachments = container.querySelector<HTMLElement>('.message-attachments')!;
  expect(attachments.textContent).toContain('draft.rs');
  expect(attachments.closest('[dir]')).toBeNull();
});

it('resolves nested automatic-direction blocks, task lists, tables, and Sortie RTL squeeze accurately', async () => {
  const body = [
    'English intro paragraph.',
    '',
    'پاراگراف فارسی.',
    '',
    '[مستندات API](https://example.com/docs)',
    '',
    '[src/main.rs](src/main.rs) را تغییر دادم.',
    '',
    '`const x = 1;` توضیح فارسی',
    '',
    '> نقل قول فارسی\n>\n> English follow-up inside quote',
    '',
    '- پاراگراف اول لیست\n\n  پاراگراف دوم لیست',
    '',
    '### فهرست کارها',
    '',
    '- [x] کار انجام‌شده\n- [ ] English task',
    '',
    '| Col | Val |',
    '| --- | --- |',
    '| a | سلام! |',
  ].join('\n');
  await act(async () =>
    root.render(
      <ChatTextDirection value="auto">
        <div className="messages full-width-tables">
          <div className="messages-content">
            <article className="message assistant">
              <div className="markdown" dir="auto">
                <Markdown text={body} />
              </div>
            </article>
          </div>
        </div>
      </ChatTextDirection>,
    ),
  );
  const topParagraphs = container.querySelectorAll('.markdown > p');
  expect(topParagraphs).toHaveLength(5);
  expect(topParagraphs[0].getAttribute('dir')).toBe('ltr');
  expect(topParagraphs[1].getAttribute('dir')).toBe('rtl');
  expect(topParagraphs[2].getAttribute('dir')).toBe('rtl');
  expect(topParagraphs[3].getAttribute('dir')).toBe('rtl');
  expect(topParagraphs[4].getAttribute('dir')).toBe('rtl');

  // Blockquote resolves to explicit rtl from its first prose paragraph while inner paragraphs stay independent.
  const blockquote = container.querySelector<HTMLElement>('.markdown blockquote')!;
  expect(blockquote.getAttribute('dir')).toBe('rtl');
  const quoteParagraphs = blockquote.querySelectorAll('p');
  expect(quoteParagraphs[0].getAttribute('dir')).toBe('rtl');
  expect(quoteParagraphs[1].getAttribute('dir')).toBe('ltr');
  expect(getComputedStyle(blockquote).paddingInlineStart).toBe('14px');
  expect(getComputedStyle(blockquote).marginInlineStart).toBe('0px');
  expect(getComputedStyle(blockquote).paddingLeft).not.toBe('14px');

  // Loose Persian list resolves ul, li, and p to rtl (never skipped by nested dir="auto").
  expect(container.querySelector('.markdown > h3')?.getAttribute('dir')).toBe('rtl');
  const lists = container.querySelectorAll<HTMLElement>('.markdown > ul');
  expect(lists).toHaveLength(2);
  expect(lists[0].getAttribute('dir')).toBe('rtl');
  expect(lists[0].querySelector('li')?.getAttribute('dir')).toBe('rtl');
  expect(lists[0].querySelector('li > p')?.getAttribute('dir')).toBe('rtl');

  // Task list resolves per item and uses logical inline-start spacing/positioning.
  const taskList = lists[1];
  expect(taskList.className).toContain('contains-task-list');
  expect(taskList.getAttribute('dir')).toBe('rtl');
  const taskItems = taskList.querySelectorAll<HTMLElement>('.task-list-item');
  expect(taskItems[0].getAttribute('dir')).toBe('rtl');
  expect(taskItems[1].getAttribute('dir')).toBe('ltr');
  expect(getComputedStyle(taskList).paddingInlineStart).toBe('0px');
  expect(getComputedStyle(taskItems[0]).paddingInlineStart).toBe('1.6em');
  expect(getComputedStyle(taskItems[0].querySelector('.task-mark')!).insetInlineStart).toBe(
    '0.1em',
  );

  // Tables keep LTR block geometry & bilateral centering while cells use plaintext bidi.
  const tableBlock = container.querySelector<HTMLElement>('.markdown-table-block')!;
  expect(tableBlock.getAttribute('dir')).toBe('ltr');
  expect(getComputedStyle(tableBlock).marginLeft).toContain('calc(');
  expect(getComputedStyle(tableBlock).marginRight).toContain('calc(');
  expect(getComputedStyle(tableBlock.querySelector('td')!).getPropertyValue('unicode-bidi')).toBe(
    'plaintext',
  );
  expect(getComputedStyle(tableBlock.querySelector('td')!).textAlign).toBe('start');

  // Sortie palette uses right-center transform-origin for RTL .markdown blocks and logical quote border color.
  document.documentElement.dataset.palette = 'sortie';
  await act(async () =>
    root.render(
      <ChatTextDirection value="rtl">
        <div className="messages">
          <div className="messages-content">
            <article className="message assistant">
              <div className="markdown" dir="rtl">
                <Markdown text={'پاراگراف فارسی\n\n> نقل قول'} />
              </div>
            </article>
          </div>
        </div>
      </ChatTextDirection>,
    ),
  );
  const sortieParagraph = container.querySelector<HTMLElement>('.markdown > p')!;
  expect(getComputedStyle(sortieParagraph).transformOrigin).toBe('right center');
});

it('applies direction to docked decisions, queued messages, filename fallbacks, new thread bar, and decision cards', async () => {
  const fileOnlyItem: Item = {
    id: 'file-only',
    threadId: 'thread',
    kind: 'user',
    state: 'complete',
    text: '',
    attachments: [{ path: '/tmp/notes.rs', name: 'notes.rs', mediaType: 'text/rust' }],
  };
  const questionItem: Item = {
    id: 'q-1',
    threadId: 'thread',
    kind: 'question',
    state: 'pending',
    text: '',
    request: {
      id: 'q-req-1',
      question: true,
      questions: [
        {
          id: 'q1',
          question: 'کدام گزینه را انتخاب می‌کنید؟',
          options: ['گزینه اول'],
        },
        {
          id: 'q2',
          question: 'سؤال دوم؟',
        },
      ],
    },
  };
  const need: NeedsHuman = {
    id: 'need-1',
    threadId: 'thread',
    threadTitle: 'Thread',
    kind: 'decision',
    title: 'تصمیم',
    url: '',
    context: 'توضیح فارسی برای تصمیم.',
    dismissed: false,
    version: '1',
    since: '2026-12-21T00:00:00Z',
  };

  await act(async () =>
    root.render(
      <>
        <ChatTextDirection value="rtl">
          <DecisionDock threadId="thread" decisions={[{ item: questionItem, need }]} fail={fail} />
          <AfterTurnRow
            thread={{ id: 'thread' }}
            message={{ item, state: 'waiting', delivery: 'queue' }}
            held={{
              id: 'queued',
              threadId: 'thread',
              prompt: mixed,
              skills: [],
              attachments: [],
              state: 'editing',
            }}
            fail={fail}
          />
          <AfterTurnRow
            thread={{ id: 'thread' }}
            message={{ item: fileOnlyItem, state: 'waiting', delivery: 'queue' }}
            fail={fail}
          />
          <DecisionBrief need={need} references={{}} />
          <QuestionCard item={questionItem} fail={fail} alwaysOpen />
        </ChatTextDirection>
        <NewThreadBar direction="rtl" start={async () => true} fail={fail} />
      </>,
    ),
  );
  // DecisionDock applies direction to question text and context while keeping multi-question count LTR.
  const dockQuestion = container.querySelector<HTMLElement>('.dock-question-text')!;
  expect(dockQuestion.getAttribute('dir')).toBe('rtl');
  expect(getComputedStyle(dockQuestion).textAlign).toBe('start');
  expect(dockQuestion.querySelector('em')?.getAttribute('dir')).toBe('ltr');
  expect(container.querySelector('.dock-context')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.dock-line')?.getAttribute('dir')).toBeNull();

  const editor = container.querySelector<HTMLTextAreaElement>(
    'textarea[aria-label="Message sent after this turn"]',
  )!;
  const row = editor.closest('li')!;
  expect(row.getAttribute('dir')).toBeNull();
  expect(editor.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.new-thread-bar textarea')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.new-thread-bar textarea')?.className).toBe('');

  // Filename-only queued fallback stays LTR (no dir="rtl") even in RTL mode.
  const fileFallback = container.querySelector<HTMLElement>('.after-turn-text')!;
  expect(fileFallback.textContent).toBe('notes.rs');
  expect(fileFallback.getAttribute('dir')).toBeNull();

  // Decision brief and QuestionCard prose/inputs follow chat direction while option chrome stays LTR.
  expect(container.querySelector('.decision-brief .markdown')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.question-prompt')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.question-option > .markdown')?.getAttribute('dir')).toBe('rtl');
  expect(container.querySelector('.question-reply textarea')?.getAttribute('dir')).toBe('rtl');

  await act(async () => {
    [...row.querySelectorAll('button')].find((button) => button.textContent === 'Cancel')?.click();
  });
  const pending = row.querySelector<HTMLElement>('.after-turn-text')!;
  expect(pending.getAttribute('dir')).toBe('rtl');
  const chrome = [row.querySelector('.after-turn-label'), ...row.querySelectorAll('button')];
  for (const element of chrome) expect(element!.closest('[dir]')).toBeNull();
});

it('keeps PlanTasks controls and counter LTR while applying chat direction to task prose', async () => {
  const tasks = [
    { id: 't1', content: 'کار اول', status: 'completed' as const },
    { id: 't2', content: 'کار دوم', status: 'in_progress' as const },
  ];
  await act(async () =>
    root.render(
      <ChatTextDirection value="rtl">
        <div className="user-text markdown" dir="rtl">
          <PlanTasks tasks={tasks} />
        </div>
      </ChatTextDirection>,
    ),
  );
  const planTasks = container.querySelector<HTMLElement>('.plan-tasks')!;
  expect(planTasks.getAttribute('dir')).toBe('ltr');
  expect(planTasks.querySelector('.plan-task-heading')?.textContent).toContain('1 / 2');
  const labels = planTasks.querySelectorAll<HTMLElement>('.plan-task > span');
  expect(labels).toHaveLength(2);
  for (const label of labels) {
    expect(label.getAttribute('dir')).toBe('rtl');
    expect(getComputedStyle(label).textAlign).toBe('start');
  }

  // Default LTR omits dir attributes on PlanTasks.
  await act(async () =>
    root.render(
      <ChatTextDirection value="ltr">
        <PlanTasks tasks={tasks} />
      </ChatTextDirection>,
    ),
  );
  expect(container.querySelector('.plan-tasks')?.getAttribute('dir')).toBeNull();
  expect(container.querySelector('.plan-task > span')?.getAttribute('dir')).toBeNull();
});
