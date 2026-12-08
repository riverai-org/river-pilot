// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { DaemonCapabilities, FileHost, FileThread } from '../src/hooks';
import { HtmlPreview } from '../src/HtmlPreview';
import { rememberable } from '../src/Memory';
import {
  clearPageGrants,
  decidePage,
  flushPageGrants,
  lapsePageReplies,
  PAGE_GRANTS_KEY,
  pageDecision,
  reloadPageGrants,
  revokePage,
} from '../src/pageBridge';
import { deliverPagePreview } from '../src/pagePreview';
import { useQuoteRequests } from '../src/QuoteSelection';
import { isUpdate } from '../src/transcriptView';
import type { Item, PageReply } from '../src/types';
import { pageReplySource, userMessageText } from '../src/userMessage';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => undefined) }));
const { submit, report } = vi.hoisted(() => ({
  submit: vi.fn(async () => undefined),
  report: vi.fn(async () => undefined),
}));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  submit,
}));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

type Submission = { id: string; threadId: string; prompt: string; page?: PageReply };

let opened = 0;
/** Each open's session and the hash the host names for it, by html. */
const hashes = new Map<string, string>();
let container: HTMLDivElement;
/** The document's action row the page's answer shows in. */
let toolbar: HTMLDivElement;
let root: Root;
const quoted = vi.fn();

beforeEach(() => {
  opened = 0;
  hashes.clear();
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const session = `reply-sess-${++opened}`;
      // The host hashes the bytes: the same html is the same hash.
      const html = (args as { html: string }).html;
      const sha256 = hashes.get(html) ?? String(hashes.size + 1).padStart(64, 'a');
      hashes.set(html, sha256);
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html`, sha256 };
    }
    return undefined;
  });
  submit.mockReset();
  submit.mockResolvedValue(undefined);
  report.mockClear();
  localStorage.clear();
  clearPageGrants();
  quoted.mockReset();
  vi.mocked(openUrl).mockClear();
  container = document.createElement('div');
  toolbar = document.createElement('div');
  document.body.append(toolbar, container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  vi.useRealTimers();
});

function QuoteSink({ threadId }: { threadId: string }) {
  useQuoteRequests(threadId, quoted);
  return null;
}

async function mount({
  pageReplies = true,
  capabilities = ['page_reply'],
  html = '<button>Go</button>',
  path = 'reports/quiz.html',
  host = null,
  target = 'thread-1',
}: {
  pageReplies?: boolean;
  capabilities?: readonly string[];
  html?: string;
  path?: string;
  host?: string | null;
  /** The thread whose message box a reply is offered to. */
  target?: string;
} = {}) {
  await act(async () => {
    root.render(
      <DaemonCapabilities value={capabilities}>
        <FileHost value={null}>
          <FileThread value="thread-1">
            <QuoteSink threadId={target} />
            <HtmlPreview
              html={html}
              name={path.slice(path.lastIndexOf('/') + 1)}
              path={path}
              dir="/ws"
              host={host}
              quoteTarget={{ threadId: target, locked: false }}
              pageReplies={pageReplies}
              toolbar={toolbar}
            />
          </FileThread>
        </FileHost>
      </DaemonCapabilities>,
    );
  });
  const frame = container.querySelector('iframe')!;
  const session = /^river-pilot-page:\/\/([^/]+)\//.exec(frame.getAttribute('src')!)![1];
  return { frame, session };
}

/** A trusted click or key press inside the frame at `at`, as the isolated world reports it. */
const gesture = (session: string, at = Date.now()) =>
  act(() => {
    deliverPagePreview({ kind: 'interact', session, at });
  });

/** A message the page posts to River Pilot. */
const post = (frame: HTMLIFrameElement, data: unknown) =>
  act(async () => {
    window.dispatchEvent(
      new MessageEvent('message', { source: frame.contentWindow, origin: 'null', data }),
    );
  });

const banner = () => container.querySelector('.html-preview-permission');
const notices = () =>
  [...container.querySelectorAll('.html-preview-notice')].map((notice) => notice.textContent);
const button = (label: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (candidate) => candidate.textContent?.trim() === label,
  );
/** The icon for the page's answer, in the action row, whichever it is. */
const toggle = () => toolbar.querySelector<HTMLButtonElement>('.html-preview-replies-toggle');
/** That icon while the page may reply. */
const indicator = () =>
  toolbar.querySelector<HTMLButtonElement>('.html-preview-replies-toggle[aria-pressed="true"]');
/** That icon while the page may not. */
const blockedIcon = () =>
  toolbar.querySelector<HTMLButtonElement>('.html-preview-replies-toggle[aria-pressed="false"]');
/** Lets the outbox's answer and the ack that follows it land. */
const settle = () => act(async () => {});

/** Puts the clock at `start + offset` milliseconds. */
const at = (start: number, offset: number) => vi.setSystemTime(start + offset);

/** A trusted click in the frame whose handler posts a reply. */
async function click(frame: HTMLIFrameElement, session: string, text: string, data?: unknown) {
  await gesture(session);
  await post(
    frame,
    data === undefined
      ? { type: 'river-pilot.reply', text }
      : { type: 'river-pilot.reply', text, data },
  );
}

/** What the outbox was handed, in order. */
const sent = () => (submit.mock.calls as unknown as [Submission][]).map(([entry]) => entry);
const sentTexts = () => sent().map((entry) => entry.page?.text);
/** What the page heard back. */
const acks = (frame: HTMLIFrameElement) => vi.spyOn(frame.contentWindow!, 'postMessage');
const statuses = (spy: ReturnType<typeof acks>) =>
  spy.mock.calls.map(([data]) => (data as { status?: string }).status).filter(Boolean);

/** Answers Always for `path` in `threadId`, as the stripe would. */
const allow = (_html: string, path: string, threadId = 'thread-1', host: string | null = null) =>
  act(() => decidePage({ threadId, host, path: `/ws/${path}` }, 'always'));

it('stays off unless opted in, whatever the page posts', async () => {
  const { frame, session } = await mount({ pageReplies: false });
  frame.focus();
  await click(frame, session, 'Should be ignored');
  expect(banner()).toBeNull();
  expect(submit).not.toHaveBeenCalled();
});

it('puts nothing above a preview until the page asks, and its answer only as an icon in the action row', async () => {
  const { frame, session } = await mount({ path: 'grant/clean.html' });
  const above = () => {
    const children = [...container.children];
    return children.slice(0, children.indexOf(frame) === -1 ? 0 : children.indexOf(frame));
  };
  expect(above()).toEqual([]);
  expect(toggle()).toBeNull();
  expect(container.textContent).not.toContain('Sandboxed preview');
  frame.focus();
  await click(frame, session, 'Ask');
  expect(above()).toEqual([banner()]);
  expect(banner()!.querySelector<HTMLElement>('[data-tooltip]')!.dataset.tooltip).toContain(
    'sandboxed and offline',
  );
  expect(banner()!.querySelector<HTMLElement>('[data-tooltip]')!.dataset.tooltip).toContain(
    'remembered for this file in this thread across file edits, thread switches, and restarts',
  );
  await act(async () => button('Always')!.click());
  await settle();
  expect(above()).toEqual([]);
  expect(indicator()!.getAttribute('aria-label')).toBe('Page replies allowed');
  expect(indicator()!.dataset.tooltip).toContain('Replies allowed');
  expect(indicator()!.dataset.tooltip).toContain('Remembered across edits and restarts');
});

it('switches the page between allowed and blocked from its icon', async () => {
  const { frame, session } = await mount({ path: 'grant/switch.html' });
  frame.focus();
  const heard = acks(frame);
  await click(frame, session, 'Allowed');
  await act(async () => button('Always')!.click());
  await settle();
  await act(async () => indicator()!.click());
  expect(indicator()).toBeNull();
  expect(blockedIcon()!.getAttribute('aria-label')).toBe('Page replies blocked');
  expect(blockedIcon()!.dataset.tooltip).toContain('Replies blocked');
  frame.focus();
  await click(frame, session, 'While blocked');
  expect(banner()).toBeNull();
  await act(async () => blockedIcon()!.click());
  expect(indicator()).not.toBeNull();
  frame.focus();
  await click(frame, session, 'Allowed again');
  await settle();
  expect(sentTexts()).toEqual(['Allowed', 'Allowed again']);
  expect(statuses(heard)).toEqual(['sent', 'dismissed', 'sent']);
});

it('takes one message per trusted gesture, only while the frame has the keyboard', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T00:00:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount();
  await allow('<button>Go</button>', 'reports/quiz.html');
  frame.focus();

  // A message from before any gesture waits, and a gesture after it does not take it.
  await post(frame, { type: 'river-pilot.reply', text: 'Early' });
  at(start, 200);
  await gesture(session);
  expect(sentTexts()).toEqual([]);

  // That gesture authorizes the next message, once.
  await post(frame, { type: 'river-pilot.reply', text: 'First' });
  await post(frame, { type: 'river-pilot.reply', text: 'Second from the same click' });
  at(start, 400);
  await gesture(session);
  expect(sentTexts()).toEqual(['First']);

  // The keyboard leaving the frame voids the gesture it had; a message without it is dropped.
  const elsewhere = document.createElement('textarea');
  document.body.append(elsewhere);
  elsewhere.focus();
  await post(frame, { type: 'river-pilot.reply', text: 'Blurred' });
  frame.focus();
  await post(frame, { type: 'river-pilot.reply', text: 'Back, but no gesture of its own' });
  expect(sentTexts()).toEqual(['First']);

  // A gesture expires.
  at(start, 1_000);
  await gesture(session);
  at(start, 3_000);
  await post(frame, { type: 'river-pilot.reply', text: 'Late' });
  expect(sentTexts()).toEqual(['First']);

  // A message that beats its gesture's report over IPC is taken with it; the
  // click's second message is not, nor a timer's posted before the next click.
  at(start, 10_000);
  await post(frame, { type: 'river-pilot.reply', text: 'Raced' });
  await post(frame, { type: 'river-pilot.reply', text: 'Second, before the report' });
  at(start, 10_020);
  await gesture(session, start + 9_995);
  at(start, 10_100);
  await post(frame, { type: 'river-pilot.reply', text: 'Timer after the click' });
  at(start, 10_300);
  await gesture(session, start + 10_290);
  expect(sentTexts()).toEqual(['First', 'Raced']);

  // `river-pilot.open` takes a gesture too: the click's own first one opens, its second does not.
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/a' });
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/b' });
  expect(vi.mocked(openUrl).mock.calls).toEqual([['https://example.com/a']]);
});

it('takes a quick second click whose message beats its report', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T00:10:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount();
  frame.focus();
  await gesture(session);
  at(start, 5);
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/first' });
  at(start, 205);
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/second' });
  at(start, 225);
  await gesture(session, start + 200);
  expect(vi.mocked(openUrl).mock.calls).toEqual([
    ['https://example.com/first'],
    ['https://example.com/second'],
  ]);
});

it('voids a waiting message when replies are turned off', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T00:20:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount();
  frame.focus();
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/waiting' });
  await mount({ pageReplies: false });
  at(start, 20);
  await gesture(session, start - 1);
  // Nor does turning them back on bring it back.
  await mount();
  await gesture(session, start - 1);
  expect(openUrl).not.toHaveBeenCalled();
});

it('refuses a gesture report that lands after replies went off and on again', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T00:40:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount();
  frame.focus();
  // The gesture happens at `start`; its report is still on its way.
  at(start, 5);
  await mount({ pageReplies: false });
  at(start, 10);
  await mount();
  at(start, 20);
  await gesture(session, start);
  at(start, 21);
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/revoked' });
  expect(openUrl).not.toHaveBeenCalled();
});

it('refuses a gesture report that lands after the keyboard left the frame and came back', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T00:50:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount();
  frame.focus();
  const elsewhere = document.createElement('textarea');
  document.body.append(elsewhere);
  at(start, 5);
  elsewhere.focus();
  at(start, 10);
  frame.focus();
  at(start, 20);
  await gesture(session, start);
  at(start, 21);
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/revoked' });
  expect(openUrl).not.toHaveBeenCalled();
  // A gesture of its own still opens.
  at(start, 30);
  await gesture(session);
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/own' });
  expect(vi.mocked(openUrl).mock.calls).toEqual([['https://example.com/own']]);
});

it('never lets a message posted in the background take a later click', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T00:30:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount();
  document.body.focus();
  await post(frame, { type: 'river-pilot.open', url: 'https://example.com/background' });
  frame.focus();
  at(start, 200);
  await gesture(session);
  expect(openUrl).not.toHaveBeenCalled();
});

it('asks once with Always or Never, holding the first reply, and sends on each click after Always', async () => {
  const { frame, session } = await mount({ path: 'grant/once.html' });
  frame.focus();
  const heard = acks(frame);
  await click(frame, session, 'One', { n: 1 });
  // A stripe above the page: one question, an (i), and exactly two answers.
  const stripe = banner()!;
  expect(stripe).not.toBeNull();
  expect(stripe.compareDocumentPosition(frame) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(stripe.textContent).toContain('Allow this page to interact with chat?');
  expect([...stripe.querySelectorAll('button')].map((each) => each.textContent)).toEqual([
    'Always',
    'Never',
  ]);
  const info = stripe.querySelector<HTMLElement>('.html-preview-permission-info')!;
  expect(info.dataset.tooltip).toContain('once.html');
  expect(info.dataset.tooltip).toContain('From once.html');
  expect(info.tabIndex).toBe(0);
  // The reply it holds is not shown, nor sent, and a second click while it asks is not taken.
  expect(stripe.textContent).not.toContain('One');
  await click(frame, session, 'Two, while it asks');
  expect(submit).not.toHaveBeenCalled();

  await act(async () => button('Always')!.click());
  await settle();
  expect(banner()).toBeNull();
  expect(indicator()).not.toBeNull();
  await click(frame, session, 'Three');
  await settle();
  expect(sent().map((entry) => [entry.page?.text, entry.page?.reviewed])).toEqual([
    ['One', false],
    ['Three', false],
  ]);
  expect(sent()[0]).toMatchObject({
    threadId: 'thread-1',
    prompt: 'From once.html: One',
    page: {
      path: '/ws/grant/once.html',
      sha256: hashes.get('<button>Go</button>'),
      data: { n: 1 },
    },
  });
  expect(statuses(heard)).toEqual(['sent', 'sent']);

  // Still one reply per gesture.
  await post(frame, { type: 'river-pilot.reply', text: 'No click of its own' });
  await settle();
  expect(submit).toHaveBeenCalledTimes(2);
});

it('dismisses the held reply on Never, and ignores the page after without asking again', async () => {
  const { frame, session } = await mount({ path: 'grant/never.html' });
  frame.focus();
  const heard = acks(frame);
  await click(frame, session, 'Nagging');
  await act(async () => button('Never')!.click());
  expect(banner()).toBeNull();
  expect(indicator()).toBeNull();
  expect(blockedIcon()).not.toBeNull();
  await click(frame, session, 'Nagging again');
  await click(frame, session, 'And again');
  expect(banner()).toBeNull();
  expect(notices()).toEqual([]);
  expect(submit).not.toHaveBeenCalled();
  expect(statuses(heard)).toEqual(['dismissed', 'dismissed', 'dismissed']);
});

it('says when the page passes the rate limit, until a place frees', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
  const start = new Date('2026-12-02T01:00:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount({ path: 'grant/limit.html' });
  await allow('<button>Go</button>', 'grant/limit.html');
  frame.focus();
  const heard = acks(frame);
  for (let reply = 0; reply < 5; reply++) {
    at(start, reply * 1_000);
    await click(frame, session, `Reply ${reply}`);
    await settle();
  }
  expect(submit).toHaveBeenCalledTimes(5);
  expect(notices()).toEqual([]);
  at(start, 6_000);
  await click(frame, session, 'Sixth');
  await settle();
  expect(submit).toHaveBeenCalledTimes(5);
  expect(notices().join()).toContain('5 replies in the last minute');
  expect(statuses(heard).at(-1)).toBe('limited');
  await act(async () => {
    vi.advanceTimersByTime(60_000);
  });
  expect(notices()).toEqual([]);
  await click(frame, session, 'Once a place frees');
  await settle();
  expect(sentTexts().at(-1)).toBe('Once a place frees');
});

it('says when a reply could not be sent, and sends it again on Retry with its id', async () => {
  const { frame, session } = await mount({ html: '<p>quiz</p>', path: 'grant/retry.html' });
  await allow('<p>quiz</p>', 'grant/retry.html');
  frame.focus();
  const heard = acks(frame);
  submit.mockRejectedValueOnce(new Error('disk full'));
  await click(frame, session, 'Use SQLite', { storage: 'sqlite' });
  await settle();
  expect(notices().join()).toContain('could not send 1 reply');
  expect(statuses(heard)).toEqual(['failed']);
  expect(report).toHaveBeenCalledWith(expect.any(Error), 'thread-1');

  await act(async () => button('Retry')!.click());
  await settle();
  expect(notices()).toEqual([]);
  expect(sent()[1].id).toBe(sent()[0].id);
  expect(sent()[1].page).toEqual({
    path: '/ws/grant/retry.html',
    sha256: hashes.get('<p>quiz</p>'),
    text: 'Use SQLite',
    data: { storage: 'sqlite' },
    reviewed: false,
  });
  expect(statuses(heard)).toEqual(['failed', 'sent']);
});

it('reports a failed send to the thread the reply was for, after the selection moved', async () => {
  const { frame, session } = await mount({ target: 'thread-A', path: 'moved.html' });
  await allow('<button>Go</button>', 'moved.html', 'thread-A');
  frame.focus();
  let fail!: (error: Error) => void;
  submit.mockImplementationOnce(
    () =>
      new Promise<undefined>((_, reject) => {
        fail = reject;
      }),
  );
  await click(frame, session, 'For A');
  await mount({ target: 'thread-B', path: 'moved.html' });
  const error = new Error('disk full');
  await act(async () => fail(error));
  expect(report).toHaveBeenCalledWith(error, 'thread-A');
});

it('names the machine a file on another host came from, and isolates grants per host', async () => {
  const { frame, session } = await mount({ host: 'peer-1', path: '/srv/quiz.html' });
  await act(() =>
    decidePage(
      {
        threadId: 'thread-1',
        host: 'peer-1',
        path: '/srv/quiz.html',
      },
      'always',
    ),
  );
  frame.focus();
  await click(frame, session, 'B');
  expect(sent()[0].page).toMatchObject({ host: 'peer-1', path: '/srv/quiz.html' });

  // Same path on local host in the same thread does NOT inherit peer-1's grant.
  const local = await mount({ host: null, path: '/srv/quiz.html' });
  expect(indicator()).toBeNull();
  local.frame.focus();
  await click(local.frame, local.session, 'Local copy');
  expect(banner()).not.toBeNull();
  expect(submit).toHaveBeenCalledTimes(1);
});

it('tells the user when the thread’s host cannot take page replies, and asks nothing', async () => {
  const { frame, session } = await mount({ capabilities: [], path: 'old.html' });
  frame.focus();
  await click(frame, session, 'Old host');
  expect(banner()).toBeNull();
  expect(notices().join()).toContain('cannot take page replies');
  await act(async () => button('×')!.click());
  expect(notices()).toEqual([]);
  expect(submit).not.toHaveBeenCalled();
});

it('attributes a reply to the document the frame shows while its replacement opens', async () => {
  const { frame, session } = await mount({ html: '<p>A</p>', path: 'a.html' });
  await allow('<p>A</p>', 'a.html');
  frame.focus();
  let finish!: () => void;
  vi.mocked(invoke).mockImplementation((command) => {
    if (command === 'page_preview_open')
      return new Promise((resolve) => {
        finish = () =>
          resolve({
            session: 'reply-sess-next',
            url: 'river-pilot-page://reply-sess-next/__riverPilot_index__.html',
            sha256: 'b'.repeat(64),
          });
      });
    return Promise.resolve(undefined);
  });
  await act(async () => {
    root.render(
      <DaemonCapabilities value={['page_reply']}>
        <FileHost value={null}>
          <FileThread value="thread-1">
            <QuoteSink threadId="thread-1" />
            <HtmlPreview
              html="<p>B</p>"
              name="b.html"
              path="b.html"
              dir="/ws"
              host={null}
              quoteTarget={{ threadId: 'thread-1', locked: false }}
              pageReplies
            />
          </FileThread>
        </FileHost>
      </DaemonCapabilities>,
    );
  });
  // The frame still shows a.html: what it posts is a.html's, and a.html's answer holds for it.
  expect(container.querySelector('iframe')).toBe(frame);
  await click(frame, session, 'From the old page');
  expect(sent()[0].page).toMatchObject({ path: '/ws/a.html', sha256: hashes.get('<p>A</p>') });
  await act(async () => finish());
  expect(container.querySelector('iframe')).not.toBe(frame);
});

it('keeps Always and Never across file edits on disk and sends with the new live sha256', async () => {
  const first = await mount({ html: '<p>v1</p>', path: 'grant/edit.html' });
  first.frame.focus();
  await click(first.frame, first.session, 'Before the edit');
  await act(async () => button('Always')!.click());
  await settle();
  expect(indicator()).not.toBeNull();
  expect(sent()[0].page?.sha256).toBe(hashes.get('<p>v1</p>'));

  // File updates on disk: grant survives, icon stays Allowed, next click sends with v2's sha256.
  const edited = await mount({ html: '<p>v2</p>', path: 'grant/edit.html' });
  expect(indicator()).not.toBeNull();
  edited.frame.focus();
  await click(edited.frame, edited.session, 'After the edit');
  await settle();
  expect(banner()).toBeNull();
  expect(sentTexts()).toEqual(['Before the edit', 'After the edit']);
  expect(sent()[1].page?.sha256).toBe(hashes.get('<p>v2</p>'));
  expect(sent()[1].page?.sha256).not.toBe(sent()[0].page?.sha256);

  // Switch to Never via header icon, then edit file again: Never also survives file edits.
  await act(async () => indicator()!.click());
  expect(blockedIcon()).not.toBeNull();
  const v3 = await mount({ html: '<p>v3</p>', path: 'grant/edit.html' });
  expect(blockedIcon()).not.toBeNull();
  const heard = acks(v3.frame);
  v3.frame.focus();
  await click(v3.frame, v3.session, 'While blocked on v3');
  expect(banner()).toBeNull();
  expect(statuses(heard)).toEqual(['dismissed']);
  expect(sentTexts()).toEqual(['Before the edit', 'After the edit']);
});

it('keeps Always and Never across thread switches while another thread asks separately', async () => {
  const { frame, session } = await mount({ target: 'thread-A', path: 'grant/thread.html' });
  frame.focus();
  await click(frame, session, 'For A');
  await act(async () => button('Always')!.click());
  await settle();
  expect(indicator()).not.toBeNull();

  // Different thread opening the same file asks independently.
  await mount({ target: 'thread-B', path: 'grant/thread.html' });
  expect(indicator()).toBeNull();
  expect(blockedIcon()).toBeNull();
  frame.focus();
  await click(frame, session, 'For B');
  expect(banner()).not.toBeNull();
  await act(async () => button('Never')!.click());
  expect(blockedIcon()).not.toBeNull();

  // Returning to thread A restores its persisted Always grant immediately.
  await mount({ target: 'thread-A', path: 'grant/thread.html' });
  expect(indicator()).not.toBeNull();
  frame.focus();
  await click(frame, session, 'For A again');
  await settle();
  expect(banner()).toBeNull();
  expect(sentTexts()).toEqual(['For A', 'For A again']);

  // Returning to thread B restores its persisted Never grant immediately.
  await mount({ target: 'thread-B', path: 'grant/thread.html' });
  expect(blockedIcon()).not.toBeNull();
  const heardB = acks(frame);
  frame.focus();
  await click(frame, session, 'For B still blocked');
  expect(banner()).toBeNull();
  expect(statuses(heardB)).toEqual(['dismissed']);
  expect(sentTexts()).toEqual(['For A', 'For A again']);
});

it('survives simulated app reload from localStorage and falls back safely on corrupt storage', async () => {
  const first = await mount({ target: 'thread-1', path: 'grant/reload.html' });
  first.frame.focus();
  await click(first.frame, first.session, 'Before reload');
  await act(async () => button('Always')!.click());
  await settle();
  expect(sentTexts()).toEqual(['Before reload']);

  // Unmount, re-hydrate store from localStorage, and mount fresh preview.
  await act(async () => root.unmount());
  root = createRoot(container);
  act(() => reloadPageGrants());
  const after = await mount({ target: 'thread-1', path: 'grant/reload.html' });
  expect(indicator()).not.toBeNull();
  after.frame.focus();
  await click(after.frame, after.session, 'After reload');
  await settle();
  expect(banner()).toBeNull();
  expect(sentTexts()).toEqual(['Before reload', 'After reload']);

  // Toggle to Blocked from header icon -> persists across another simulated reload.
  await act(async () => indicator()!.click());
  expect(blockedIcon()).not.toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  act(() => reloadPageGrants());
  const blocked = await mount({ target: 'thread-1', path: 'grant/reload.html' });
  expect(blockedIcon()).not.toBeNull();
  const heard = acks(blocked.frame);
  blocked.frame.focus();
  await click(blocked.frame, blocked.session, 'Blocked after reload');
  expect(banner()).toBeNull();
  expect(statuses(heard)).toEqual(['dismissed']);

  // Explicit revoke persists removal so reload asks again.
  act(() => revokePage({ threadId: 'thread-1', host: null, path: '/ws/grant/reload.html' }));
  await act(async () => root.unmount());
  root = createRoot(container);
  act(() => reloadPageGrants());
  const revoked = await mount({ target: 'thread-1', path: 'grant/reload.html' });
  expect(toggle()).toBeNull();
  revoked.frame.focus();
  await click(revoked.frame, revoked.session, 'After revoke');
  expect(banner()).not.toBeNull();

  // Corrupt localStorage falls back safely to unasked without throwing.
  localStorage.setItem(PAGE_GRANTS_KEY, '{corrupt json');
  await act(async () => root.unmount());
  root = createRoot(container);
  expect(() => act(() => reloadPageGrants())).not.toThrow();
  const recovered = await mount({ target: 'thread-1', path: 'grant/reload.html' });
  expect(toggle()).toBeNull();
  recovered.frame.focus();
  await click(recovered.frame, recovered.session, 'After corrupt storage');
  expect(banner()).not.toBeNull();
});

it('reports persistence failure and marks blocked choice session-only when readable storage refuses writes', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  const other = { threadId: 'thread-1', host: null, path: '/ws/grant/other.html' };
  act(() => {
    decidePage(other, 'always');
  });
  const { frame, session } = await mount({ target: 'thread-1', path: 'grant/unwritable.html' });
  frame.focus();
  await click(frame, session, 'Initially allowed');
  await act(async () => button('Always')!.click());
  await settle();
  expect(indicator()!.dataset.tooltip).toContain('Remembered across edits and restarts');

  // Storage stays readable (still holds Always) but refuses all writes and removals.
  const quotaError = Object.assign(new Error('quota exceeded'), { name: 'QuotaExceededError' });
  const setSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
    throw quotaError;
  });
  const removeSpy = vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(() => {
    throw quotaError;
  });
  try {
    const heard = acks(frame);
    await act(async () => indicator()!.click());
    expect(report).toHaveBeenCalledWith(expect.any(Error), 'thread-1');
    expect(blockedIcon()).not.toBeNull();
    expect(blockedIcon()!.dataset.tooltip).toContain('for this session only');
    expect(blockedIcon()!.dataset.tooltip).not.toContain('Remembered across edits and restarts');

    // Blocking remains effective in memory even after reloading against the stale Always on disk.
    act(() => reloadPageGrants());
    expect(blockedIcon()).not.toBeNull();
    expect(blockedIcon()!.dataset.tooltip).toContain('for this session only');
    frame.focus();
    await click(frame, session, 'Blocked in memory');
    expect(banner()).toBeNull();
    expect(statuses(heard)).toEqual(['dismissed']);
    expect(submit).toHaveBeenCalledTimes(1);
  } finally {
    setSpy.mockRestore();
    removeSpy.mockRestore();
  }

  // Once storage recovers, a deferred recency flush persists the pending Never and refreshes the tooltip.
  act(() => {
    expect(pageDecision(other)).toBe('always');
    vi.advanceTimersByTime(1_000);
  });
  expect(blockedIcon()!.dataset.tooltip).toContain('Remembered across edits and restarts');
  act(() => reloadPageGrants());
  expect(blockedIcon()).not.toBeNull();
  expect(flushPageGrants()).toBe(true);
});

it('disables replies immediately when global pageReplies turns off while keeping saved grants dormant', async () => {
  const always = await mount({ html: '<p>always</p>', path: 'grant/off.html' });
  await allow('<p>always</p>', 'grant/off.html');
  act(() =>
    decidePage({ threadId: 'thread-1', host: null, path: '/ws/grant/never.html' }, 'never'),
  );
  await mount({ html: '<p>always</p>', pageReplies: false, path: 'grant/off.html' });
  expect(indicator()).toBeNull();
  always.frame.focus();
  await click(always.frame, always.session, 'While off');
  expect(banner()).toBeNull();
  expect(submit).not.toHaveBeenCalled();
  // Saved grants stay dormant rather than wiped.
  expect(
    pageDecision({
      threadId: 'thread-1',
      host: null,
      path: '/ws/grant/never.html',
    }),
  ).toBe('never');
  // Re-enabling restores the dormant grant cleanly.
  await mount({ html: '<p>always</p>', pageReplies: true, path: 'grant/off.html' });
  expect(indicator()).not.toBeNull();
  always.frame.focus();
  await click(always.frame, always.session, 'Back on');
  await settle();
  expect(banner()).toBeNull();
  expect(sentTexts()).toEqual(['Back on']);
});

it('drops a reply held for the answer when replies go off, and Always sends only a fresh one', async () => {
  const { frame, session } = await mount({ path: 'grant/held-off.html' });
  frame.focus();
  const heard = acks(frame);
  await click(frame, session, 'Choice A');
  expect(banner()).not.toBeNull();
  await mount({ path: 'grant/held-off.html', pageReplies: false });
  expect(banner()).toBeNull();
  expect(statuses(heard)).toEqual(['dismissed']);
  await mount({ path: 'grant/held-off.html' });
  // Back on, nothing is asked until the page replies again.
  expect(banner()).toBeNull();
  frame.focus();
  await click(frame, session, 'Choice B');
  expect(banner()).not.toBeNull();
  await act(async () => button('Always')!.click());
  await settle();
  expect(sentTexts()).toEqual(['Choice B']);
});

it('drops a reply held for the answer on a thread switch, and does not bring it back', async () => {
  const { frame, session } = await mount({ target: 'thread-A', path: 'grant/held-thread.html' });
  frame.focus();
  const heard = acks(frame);
  await click(frame, session, 'Held for A');
  expect(banner()).not.toBeNull();
  await mount({ target: 'thread-B', path: 'grant/held-thread.html' });
  expect(banner()).toBeNull();
  expect(statuses(heard)).toEqual(['dismissed']);
  await mount({ target: 'thread-A', path: 'grant/held-thread.html' });
  expect(banner()).toBeNull();
  frame.focus();
  await click(frame, session, 'Fresh for A');
  await act(async () => button('Always')!.click());
  await settle();
  expect(sentTexts()).toEqual(['Fresh for A']);
});

it('tells every preview’s page its held reply was dropped when replies go off, once each', async () => {
  const render = (pageReplies: boolean) =>
    act(async () => {
      root.render(
        <DaemonCapabilities value={['page_reply']}>
          <FileHost value={null}>
            <FileThread value="thread-1">
              <QuoteSink threadId="thread-1" />
              {['one', 'two'].map((name) => (
                <HtmlPreview
                  key={name}
                  html={`<p>${name}</p>`}
                  name={`${name}.html`}
                  path={`multi/${name}.html`}
                  dir="/ws"
                  host={null}
                  quoteTarget={{ threadId: 'thread-1', locked: false }}
                  pageReplies={pageReplies}
                />
              ))}
            </FileThread>
          </FileHost>
        </DaemonCapabilities>,
      );
    });
  await render(true);
  const frames = [...container.querySelectorAll('iframe')];
  const sessions = frames.map(
    (frame) => /^river-pilot-page:\/\/([^/]+)\//.exec(frame.getAttribute('src')!)![1],
  );
  const heard = frames.map(acks);
  for (const [index, frame] of frames.entries()) {
    frame.focus();
    await click(frame, sessions[index], `Held ${index}`);
  }
  expect(container.querySelectorAll('.html-preview-permission')).toHaveLength(2);
  await render(false);
  await render(true);
  expect(heard.map(statuses)).toEqual([['dismissed'], ['dismissed']]);
  expect(container.querySelectorAll('.html-preview-permission')).toHaveLength(0);
});

it('drops a held reply on a lapse from elsewhere once', async () => {
  const { frame, session } = await mount({ path: 'grant/app-switch.html' });
  frame.focus();
  const heard = acks(frame);
  await click(frame, session, 'Held');
  expect(banner()).not.toBeNull();
  act(() => lapsePageReplies());
  expect(banner()).toBeNull();
  act(() => lapsePageReplies());
  expect(statuses(heard)).toEqual(['dismissed']);
});

it('tells the page of a held reply a lapse dropped in the same batch that held it', async () => {
  const { frame, session } = await mount({ path: 'grant/batch.html' });
  frame.focus();
  const heard = acks(frame);
  await gesture(session);
  await act(async () => {
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.reply', text: 'Raced' },
      }),
    );
    lapsePageReplies();
  });
  expect(banner()).toBeNull();
  expect(statuses(heard)).toEqual(['dismissed']);
});

it('tells the page of a reply whose send fails once it is blocked, and keeps nothing for Retry', async () => {
  const { frame, session } = await mount({ path: 'grant/fail-after-revoke.html' });
  await allow('<button>Go</button>', 'grant/fail-after-revoke.html');
  frame.focus();
  const heard = acks(frame);
  let fail: (error: Error) => void = () => {};
  submit.mockImplementation(
    () =>
      new Promise<undefined>((_resolve, reject) => {
        fail = reject;
      }),
  );
  await click(frame, session, 'On its way');
  expect(submit).toHaveBeenCalledTimes(1);
  await act(async () => indicator()!.click());
  await act(async () => fail(new Error('disk full')));
  expect(statuses(heard)).toEqual(['dismissed']);
  expect(notices()).toEqual([]);
  await act(async () => blockedIcon()!.click());
  frame.focus();
  await click(frame, session, 'Fresh');
  expect(submit).toHaveBeenCalledTimes(2);
});

it('drops failed replies when blocked, so allowing again starts from free places', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T05:00:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount({ path: 'grant/revoke-full.html' });
  await allow('<button>Go</button>', 'grant/revoke-full.html');
  frame.focus();
  const heard = acks(frame);
  submit.mockRejectedValue(new Error('disk full'));
  for (let reply = 1; reply <= 8; reply++) {
    at(start, reply * 15_000);
    await click(frame, session, `Failed ${reply}`);
    await settle();
  }
  expect(notices().join()).toContain('could not send 8 replies');
  await act(async () => indicator()!.click());
  expect(notices()).toEqual([]);
  expect(statuses(heard).filter((status) => status === 'dismissed')).toHaveLength(8);
  await act(async () => blockedIcon()!.click());
  at(start, 9 * 15_000);
  frame.focus();
  await click(frame, session, 'Allowed again');
  await settle();
  expect(submit).toHaveBeenCalledTimes(9);
  // Only the reply sent once allowed again is kept; Retry sends nothing from before.
  expect(notices().join()).toContain('could not send 1 reply');
  submit.mockClear();
  submit.mockResolvedValue(undefined);
  await act(async () => button('Retry')!.click());
  await settle();
  expect(sentTexts()).toEqual(['Allowed again']);
});

it('counts a reply held for the answer within the places sends still on their way hold', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T06:00:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount({ path: 'grant/revoke-in-flight.html' });
  await allow('<button>Go</button>', 'grant/revoke-in-flight.html');
  frame.focus();
  const saves: Array<{ done(): void }> = [];
  submit.mockImplementation(
    () =>
      new Promise<undefined>((resolve) => {
        saves.push({ done: () => resolve(undefined) });
      }),
  );
  for (let reply = 1; reply <= 8; reply++) {
    at(start, reply * 15_000);
    await click(frame, session, `On its way ${reply}`);
  }
  expect(saves).toHaveLength(8);
  // A reset of the answer (as a thread switch makes) leaves the page unasked.
  act(() =>
    revokePage({ threadId: 'thread-1', host: null, path: '/ws/grant/revoke-in-flight.html' }),
  );
  // Eight places still taken: the page's next reply is refused, not held, and the notice says so.
  at(start, 9 * 15_000);
  frame.focus();
  await click(frame, session, 'No place');
  expect(banner()).toBeNull();
  expect(notices().join()).toContain('still being sent');
  // One saved frees a place: the next reply is held, and Always sends it.
  await act(async () => saves[0].done());
  at(start, 10 * 15_000);
  await click(frame, session, 'Has a place');
  expect(banner()).not.toBeNull();
  await act(async () => button('Always')!.click());
  expect(saves).toHaveLength(9);
  expect(sentTexts().slice(-1)).toEqual(['Has a place']);
});

it('keeps the answer across overlapping file edits and sends with the shown bytes’ sha256', async () => {
  const { frame, session } = await mount({ html: '<p>A</p>', path: 'grant/race.html' });
  frame.focus();
  await click(frame, session, 'Allowed for A');
  await act(async () => button('Always')!.click());
  await settle();
  expect(indicator()).not.toBeNull();

  // B's preview is still opening when the file updates to C.
  const opens: Array<() => void> = [];
  const real = vi.mocked(invoke).getMockImplementation()!;
  vi.mocked(invoke).mockImplementation((command, args) => {
    if (command === 'page_preview_open' && (args as { html: string }).html === '<p>B</p>')
      return new Promise((resolve) => opens.push(() => resolve(real(command, args))));
    return real(command, args);
  });
  await mount({ html: '<p>B</p>', path: 'grant/race.html' });
  expect(indicator()).not.toBeNull();
  const next = await mount({ html: '<p>C</p>', path: 'grant/race.html' });
  await act(async () => opens.forEach((open) => open()));
  expect(indicator()).not.toBeNull();
  next.frame.focus();
  await click(next.frame, next.session, 'On C');
  await settle();
  expect(banner()).toBeNull();
  expect(submit).toHaveBeenCalledTimes(2);
  expect(sent()[1].page).toMatchObject({
    path: '/ws/grant/race.html',
    sha256: hashes.get('<p>C</p>'),
    text: 'On C',
  });
});

it('keeps every reply that failed, and sends them all again on Retry', async () => {
  const { frame, session } = await mount({ path: 'grant/failures.html' });
  await allow('<button>Go</button>', 'grant/failures.html');
  frame.focus();
  const fails: Array<(error: Error) => void> = [];
  submit.mockImplementation(
    () =>
      new Promise<undefined>((_, reject) => {
        fails.push(reject);
      }),
  );
  await click(frame, session, 'First');
  await click(frame, session, 'Second');
  await act(async () => fails.forEach((fail) => fail(new Error('disk full'))));
  expect(notices().join()).toContain('could not send 2 replies');
  expect(report).toHaveBeenCalledTimes(2);
  submit.mockResolvedValue(undefined);
  await act(async () => button('Retry')!.click());
  await settle();
  expect(notices()).toEqual([]);
  expect(sentTexts()).toEqual(['First', 'Second', 'First', 'Second']);
});

it('never drops a reply it took: past eight failed, the next is refused, and × clears them', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T02:00:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount({ path: 'grant/full.html' });
  await allow('<button>Go</button>', 'grant/full.html');
  frame.focus();
  const heard = acks(frame);
  submit.mockRejectedValue(new Error('disk full'));
  for (let reply = 1; reply <= 9; reply++) {
    at(start, reply * 15_000);
    await click(frame, session, `Failed reply ${reply}`);
    await settle();
  }
  expect(submit).toHaveBeenCalledTimes(8);
  expect(notices().join()).toContain('could not send 8 replies');
  expect(notices().join()).toContain('It can reply again once they are sent or dismissed');
  await act(async () => button('×')!.click());
  expect(notices()).toEqual([]);
  expect(statuses(heard).filter((status) => status === 'dismissed')).toHaveLength(8);
});

it('counts replies still on their way against its places, and says so before they settle', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T03:00:00Z').getTime();
  at(start, 0);
  const { frame, session } = await mount({ path: 'grant/in-flight.html' });
  await allow('<button>Go</button>', 'grant/in-flight.html');
  frame.focus();
  const saves: Array<{ done(): void; fail(error: Error): void }> = [];
  submit.mockImplementation(
    () =>
      new Promise<undefined>((resolve, reject) => {
        saves.push({ done: () => resolve(undefined), fail: reject });
      }),
  );
  for (let reply = 1; reply <= 9; reply++) {
    at(start, reply * 15_000);
    await click(frame, session, `On its way ${reply}`);
  }
  expect(saves).toHaveLength(8);
  expect(notices().join()).toContain('still being sent');
  // One saved frees a place: the notice goes.
  await act(async () => saves[0].done());
  expect(notices()).toEqual([]);
  // The rest fail, and every one of them stays for Retry.
  await act(async () => saves.slice(1).forEach((save) => save.fail(new Error('disk full'))));
  expect(notices().join()).toContain('could not send 7 replies');
});

it('lets replies from bytes no longer shown take no places from the new ones', async () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const start = new Date('2026-12-02T04:00:00Z').getTime();
  at(start, 0);
  const first = await mount({ html: '<p>A</p>', path: 'grant/stale.html' });
  await allow('<p>A</p>', 'grant/stale.html');
  first.frame.focus();
  const fails: Array<(error: Error) => void> = [];
  submit.mockImplementation(
    () =>
      new Promise<undefined>((_, reject) => {
        fails.push(reject);
      }),
  );
  for (let reply = 1; reply <= 8; reply++) {
    at(start, reply * 15_000);
    await click(first.frame, first.session, `From A ${reply}`);
  }
  expect(fails).toHaveLength(8);
  const next = await mount({ html: '<p>B</p>', path: 'grant/stale.html' });
  await act(async () => fails.forEach((fail) => fail(new Error('disk full'))));
  // Each failure still reaches its thread; none takes a place from B's page.
  expect(report).toHaveBeenCalledTimes(8);
  expect(notices()).toEqual([]);
  next.frame.focus();
  at(start, 200_000);
  submit.mockResolvedValue(undefined);
  await click(next.frame, next.session, 'From B');
  await settle();
  expect(banner()).toBeNull();
  expect(notices()).toEqual([]);
  expect(sent().at(-1)?.page).toMatchObject({
    text: 'From B',
    sha256: hashes.get('<p>B</p>'),
  });
});

it('opens a reply source on the machine it recorded, whatever thread shows it', () => {
  const page = (host?: string): PageReply => ({
    ...(host ? { host } : {}),
    path: '/srv/quiz.html',
    sha256: 'a'.repeat(64),
    text: 'A',
    reviewed: true,
  });
  // The same path on two hosts opens on each one's own machine.
  expect(pageReplySource(page('peer-1'), 'self', 't')).toEqual({
    machine: { path: '/srv/quiz.html', host: 'peer-1', threadId: 't' },
  });
  expect(pageReplySource(page('peer-2'), 'self', 't')).toEqual({
    machine: { path: '/srv/quiz.html', host: 'peer-2', threadId: 't' },
  });
  // This machine's own file opens here even in a remote thread's chat.
  expect(pageReplySource(page('self'), 'self', 't')).toEqual({
    machine: { path: '/srv/quiz.html', host: null, threadId: 't' },
  });
  // A reply that names no machine resolves in its thread's workspace.
  expect(pageReplySource(page(), 'self', 't')).toEqual({ workspace: '/srv/quiz.html' });
});

it('shows clean reply body, keeps PageReply visible in transcript, and excludes it from user memory', () => {
  const item: Item = {
    id: 'i1',
    threadId: 't1',
    kind: 'user',
    state: 'complete',
    text: 'From quiz.html: Use SQLite',
    message: {
      type: 'text',
      text: 'From quiz.html: Use SQLite',
      page: {
        path: 'reports/quiz.html',
        sha256: '0123456789abcdef0123456789abcdef',
        text: 'Use SQLite',
        data: { storage: 'sqlite' },
        reviewed: true,
      },
    },
  };
  expect(isUpdate(item)).toBe(true);
  expect(userMessageText(item)).toBe('Use SQLite');
  expect(rememberable(item)).toBe(false);

  // Unknown future user message types stay visible and fall back to item.text.
  const future = {
    ...item,
    text: 'Future message fallback',
    message: { type: 'future_kind' } as unknown as Item['message'],
  };
  expect(isUpdate(future)).toBe(true);
  expect(userMessageText(future)).toBe('Future message fallback');
});
