// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { ChatMarkdown, DaemonCapabilities } from '../src/hooks';
import { knownPrs } from '../src/githubRepositories';
import { Markdown } from '../src/Markdown';
import {
  PR_PREVIEW_REFRESH_MS,
  SETTLED_PR_PREVIEW_REFRESH_MS,
  pullRequestUrl,
} from '../src/prPreviews';
import { THREAD_TOOLTIP_DELAY_MS } from '../src/ThreadTooltip';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));

const repoUrl = 'https://github.com/acme/app';

/** The one observer the previews create, which tests drive by hand. */
let intersect: IntersectionObserverCallback | undefined;
const observed = new Set<Element>();
globalThis.IntersectionObserver = class {
  constructor(callback: IntersectionObserverCallback) {
    intersect = callback;
  }
  observe(element: Element) {
    observed.add(element);
  }
  unobserve(element: Element) {
    observed.delete(element);
  }
  disconnect() {}
} as unknown as typeof IntersectionObserver;

let root: Root;
let container: HTMLDivElement;

function record(number: number, patch: Record<string, unknown> = {}) {
  const url = `${repoUrl}/pull/${number}`;
  return {
    id: url,
    url,
    number,
    title: `Retry policy ${number}`,
    state: 'OPEN',
    isDraft: false,
    headRefName: 'eli/retry',
    headRefOid: 'abc',
    baseRefName: 'main',
    reviewDecision: 'REVIEW_REQUIRED',
    checks: 'pending',
    checkDetails: [{ name: 'test', state: 'pending', link: '' }],
    mergeable: 'MERGEABLE',
    mergeStateStatus: 'BLOCKED',
    mergedAt: null,
    ...patch,
  };
}

/** Answers each `pr_preview` read with `reply(url)`. */
function answer(reply: (url: string) => unknown) {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const { operation, input } = args as { operation: string; input: { url: string } };
    if (command !== 'workflow' || operation !== 'pr_preview') throw new Error('unexpected call');
    return { pr: reply(input.url), note: null };
  });
}

const reads = () =>
  vi.mocked(invoke).mock.calls.map(([, args]) => (args as { input: { url: string } }).input.url);

/** Renders `text` as an agent reply, in the chat unless `chat` is false, for a daemon that
 * lists `capabilities`. */
async function render(text: string, chat = true, capabilities = ['pr_preview']) {
  const markdown = <Markdown text={text} repoUrl={repoUrl} prs={knownPrs([])} listed={[]} />;
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        {chat ? <ChatMarkdown value>{markdown}</ChatMarkdown> : markdown}
      </DaemonCapabilities>,
    ),
  );
}

async function onScreen(elements: Element[], visible = true) {
  await act(async () =>
    intersect!(
      elements.map((target) => ({
        target,
        isIntersecting: visible,
      })) as IntersectionObserverEntry[],
      {} as IntersectionObserver,
    ),
  );
}

const link = (text: string) =>
  [...container.querySelectorAll('a')].find((a) => a.textContent === text)!;
const dot = (text: string) => link(text).querySelector('.pr-reference-dot')!;
const card = () => document.querySelector<HTMLElement>('.pr-preview');

async function hover(element: Element) {
  await act(async () => {
    element.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    await vi.advanceTimersByTimeAsync(THREAD_TOOLTIP_DELAY_MS);
  });
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  Object.assign(HTMLElement.prototype, {
    showPopover(this: HTMLElement) {
      this.setAttribute('data-open', '');
    },
    hidePopover(this: HTMLElement) {
      this.removeAttribute('data-open');
    },
  });
  vi.useFakeTimers();
  vi.mocked(invoke).mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  Reflect.deleteProperty(HTMLElement.prototype, 'showPopover');
  Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
  vi.useRealTimers();
  vi.clearAllMocks();
});

it.each([
  [`${repoUrl}/pull/12`, `${repoUrl}/pull/12`],
  [`${repoUrl}/pull/12/files`, `${repoUrl}/pull/12`],
  [`${repoUrl}/pull/12#issuecomment-1`, `${repoUrl}/pull/12`],
  [`${repoUrl}/pull/12?w=1`, `${repoUrl}/pull/12`],
  ['https://GitHub.com/Org/Repo.js/pull/3', 'https://github.com/Org/Repo.js/pull/3'],
  [`${repoUrl}/pull/12abc`, undefined],
  [`${repoUrl}/pull/0`, undefined],
  [`${repoUrl}/issues/12`, undefined],
  [`${repoUrl}/pulls`, undefined],
  ['https://github.com.evil.example/org/repo/pull/12', undefined],
  ['https://example.com/org/repo/pull/12', undefined],
  [undefined, undefined],
])('reads the pull request a link points at: %s', (href, url) => {
  expect(pullRequestUrl(href)).toBe(url);
});

it('reads only the PRs whose links are on screen, once each, and colors their dots', async () => {
  answer((url) =>
    record(Number(url.split('/').pop()), url.endsWith('/102') ? { checks: 'passed' } : {}),
  );
  await render('Opened #101 and #102; #101 again.\n\nLater: #103.');
  expect(reads()).toEqual([]);
  expect(dot('#101').className).toBe('pr-reference-dot unknown');

  const first = [...container.querySelectorAll('a')].slice(0, 3);
  await onScreen(first);
  expect(reads()).toEqual([`${repoUrl}/pull/101`, `${repoUrl}/pull/102`]);
  expect(vi.mocked(invoke).mock.calls[0]).toEqual([
    'workflow',
    { threadId: '', operation: 'pr_preview', input: { url: `${repoUrl}/pull/101` } },
  ]);
  for (const element of container.querySelectorAll('a'))
    expect(element.querySelectorAll('.pr-reference-dot')).toHaveLength(1);
  expect(dot('#102').className).toBe('pr-reference-dot passed');
  expect(link('#101').textContent).toBe('#101');
  expect(
    [...container.querySelectorAll('a')]
      .filter((element) => element.textContent === '#101')
      .map((element) => element.querySelector('.pr-reference-dot')!.className),
  ).toEqual(['pr-reference-dot pending', 'pr-reference-dot pending']);
  expect(dot('#103').className).toBe('pr-reference-dot unknown');
});

it('shows the title, status, merge details and branches while the link is hovered', async () => {
  answer((url) => record(Number(url.split('/').pop())));
  await render('Opened #111.');
  await act(async () => link('#111').dispatchEvent(new MouseEvent('mouseover', { bubbles: true })));
  expect(card()).toBeNull();
  await act(async () => vi.advanceTimersByTimeAsync(THREAD_TOOLTIP_DELAY_MS));
  const shown = card()!;
  expect(shown.hasAttribute('data-open')).toBe(true);
  expect(link('#111').getAttribute('aria-describedby')).toBe(shown.id);
  expect(shown.querySelector('strong')?.textContent).toBe('Retry policy 111');
  expect(shown.textContent).toContain('acme/app#111');
  expect(shown.textContent).toContain('Open · Checks pending');
  expect(shown.textContent).toContain('1 pending · review required');
  expect(shown.textContent).toContain('eli/retry → main');

  await act(async () => link('#111').dispatchEvent(new MouseEvent('mouseout', { bubbles: true })));
  expect(card()).not.toBeNull();
  await act(async () => vi.advanceTimersByTimeAsync(THREAD_TOOLTIP_DELAY_MS));
  expect(card()).toBeNull();
  expect(link('#111').hasAttribute('aria-describedby')).toBe(false);

  await hover(link('#111'));
  await act(async () => container.dispatchEvent(new Event('scroll')));
  expect(card()?.hasAttribute('data-open')).toBe(true);
  await act(async () =>
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
  );
  expect(card()).toBeNull();
  expect(reads()).toEqual([`${repoUrl}/pull/111`]);
});

it('keeps the card while the pointer crosses onto it and stays there to read', async () => {
  answer((url) => record(Number(url.split('/').pop())));
  await render('Opened #112.');
  await hover(link('#112'));
  const shown = card()!;
  const move = (from: Element, to: Element | null) =>
    act(async () =>
      from.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: to })),
    );
  await move(link('#112'), shown);
  await act(async () => vi.advanceTimersByTimeAsync(THREAD_TOOLTIP_DELAY_MS * 4));
  expect(card()).toBe(shown);
  // Clicking inside the card, as when selecting its text, keeps it too.
  await act(async () => shown.dispatchEvent(new Event('pointerdown', { bubbles: true })));
  expect(card()).toBe(shown);

  await move(shown, null);
  await act(async () => vi.advanceTimersByTimeAsync(THREAD_TOOLTIP_DELAY_MS));
  expect(card()).toBeNull();
});

it('says why a PR could not be read and keeps its dot neutral', async () => {
  answer(() => {
    throw new Error('GraphQL: Could not resolve to a PullRequest with the number of 121.');
  });
  await render('See #121.');
  await hover(link('#121'));
  expect(card()?.textContent).toContain(
    'Could not read this pull request: GraphQL: Could not resolve to a PullRequest',
  );
  expect(dot('#121').className).toBe('pr-reference-dot unknown');
});

it('shows no error while the link to the daemon is down, and reads again once it is back', async () => {
  // The attached client rejects a call it could not deliver with a prefixed string.
  vi.mocked(invoke).mockRejectedValue('[link] the host is unreachable');
  await render('See #125.');
  await onScreen([link('#125')]);
  await hover(link('#125'));
  expect(card()?.textContent).toContain('Reading the pull request…');
  expect(card()?.textContent).not.toContain('unreachable');

  answer((url) => record(Number(url.split('/').pop()), { checks: 'failed' }));
  await act(async () => vi.advanceTimersByTimeAsync(PR_PREVIEW_REFRESH_MS / 2));
  // Read on screen and again on hover, both cut short, then on the next refresh.
  expect(reads()).toEqual(Array(3).fill(`${repoUrl}/pull/125`));
  expect(dot('#125').className).toBe('pr-reference-dot failed');
  expect(card()?.textContent).toContain('Open · Checks failed');

  // Once the daemon is gone again, the last observation stays, marked stale.
  vi.mocked(invoke).mockRejectedValue('[link] the host is unreachable');
  await act(async () => vi.advanceTimersByTimeAsync(PR_PREVIEW_REFRESH_MS));
  expect(dot('#125').className).toBe('pr-reference-dot failed stale');
  expect(card()?.textContent).toContain('Last seen: Checks failed · Stale');
  expect(card()?.textContent).not.toContain('unreachable');
});

it('marks a preview stale while a refresh waits on an unreachable daemon, and fresh once it answers', async () => {
  answer((url) => record(Number(url.split('/').pop()), { checks: 'passed' }));
  await render('See #128.');
  await onScreen([link('#128')]);
  expect(dot('#128').className).toBe('pr-reference-dot passed');

  // A call to a daemon the link cannot reach stays pending until the link returns.
  let reconnect: (value: unknown) => void = () => {};
  vi.mocked(invoke).mockImplementation(() => new Promise((resolve) => (reconnect = resolve)));
  await act(async () => vi.advanceTimersByTimeAsync(PR_PREVIEW_REFRESH_MS));
  expect(reads()).toHaveLength(2);
  expect(dot('#128').className).toBe('pr-reference-dot passed');
  await act(async () => vi.advanceTimersByTimeAsync(PR_PREVIEW_REFRESH_MS));
  expect(reads()).toHaveLength(2);
  expect(dot('#128').className).toBe('pr-reference-dot passed stale');
  await hover(link('#128'));
  expect(card()?.textContent).toContain('Last seen: Checks passed · Stale');

  await act(async () => reconnect({ pr: record(128, { checks: 'failed' }), note: null }));
  expect(dot('#128').className).toBe('pr-reference-dot failed');
  expect(card()?.textContent).toContain('Open · Checks failed');
});

it('marks a preview stale when the daemon answers with an older observation', async () => {
  vi.mocked(invoke).mockResolvedValue({
    pr: record(126, { checks: 'passed' }),
    note: 'GitHub GraphQL quota is low; River Pilot paused PR polling until the window resets',
  });
  await render('See #126.');
  await hover(link('#126'));
  expect(dot('#126').className).toBe('pr-reference-dot passed stale');
  expect(card()?.textContent).toContain('River Pilot paused PR polling');
});

it('cancels a card still on its way when Escape, a click or leaving the window dismisses it', async () => {
  answer((url) => record(Number(url.split('/').pop())));
  await render('See #127.');
  for (const dismiss of [
    () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })),
    () => document.body.dispatchEvent(new Event('pointerdown', { bubbles: true })),
    () => window.dispatchEvent(new Event('blur')),
  ]) {
    await act(async () =>
      link('#127').dispatchEvent(new MouseEvent('mouseover', { bubbles: true })),
    );
    await act(async () => dismiss());
    await act(async () => vi.advanceTimersByTimeAsync(THREAD_TOOLTIP_DELAY_MS * 2));
    expect(card()).toBeNull();
    await act(async () =>
      link('#127').dispatchEvent(new MouseEvent('mouseout', { bubbles: true })),
    );
  }
});

it('keeps every shown preview, however many links are on screen', async () => {
  answer((url) => record(Number(url.split('/').pop()), { checks: 'passed' }));
  const numbers = Array.from({ length: 501 }, (_, index) => 2000 + index);
  await render(numbers.map((number) => `#${number}`).join(' '));
  await onScreen([...container.querySelectorAll('a')]);
  expect(new Set(reads()).size).toBe(501);
  for (const number of [2000, 2250, 2500])
    expect(dot(`#${number}`).className).toBe('pr-reference-dot passed');
});

it('reads an open PR on screen again each minute, and a merged one rarely', async () => {
  let merged = false;
  answer((url) => {
    const number = Number(url.split('/').pop());
    return number === 132 || merged
      ? record(number, { state: 'MERGED', mergedAt: '2026-11-09T12:00:00Z' })
      : record(number);
  });
  await render('#131 and #132.');
  await onScreen([link('#131'), link('#132')]);
  expect(dot('#132').className).toBe('pr-reference-dot merged');
  merged = true;
  await act(async () => vi.advanceTimersByTimeAsync(PR_PREVIEW_REFRESH_MS));
  expect(reads()).toEqual([`${repoUrl}/pull/131`, `${repoUrl}/pull/132`, `${repoUrl}/pull/131`]);
  expect(dot('#131').className).toBe('pr-reference-dot merged');
  await hover(link('#131'));
  expect(card()?.textContent).toContain('Merged Nov 9, 2026');

  await act(async () => vi.advanceTimersByTimeAsync(SETTLED_PR_PREVIEW_REFRESH_MS));
  expect(reads().filter((url) => url.endsWith('/132'))).toHaveLength(2);

  await onScreen([link('#131'), link('#132')], false);
  const before = reads().length;
  await act(async () => vi.advanceTimersByTimeAsync(SETTLED_PR_PREVIEW_REFRESH_MS * 2));
  expect(reads()).toHaveLength(before);
});

it('opens the PR on click and leaves PR links outside the chat or on an older daemon plain', async () => {
  answer((url) => record(Number(url.split('/').pop())));
  await render('Opened #141.');
  await act(async () => link('#141').click());
  expect(openUrl).toHaveBeenCalledWith(`${repoUrl}/pull/141`);

  await render('Opened #142.', false);
  expect(link('#142').querySelector('.pr-reference-dot')).toBeNull();
  expect(observed.has(link('#142'))).toBe(false);
  await hover(link('#142'));
  expect(card()).toBeNull();

  // A daemon from before `pr_preview` leaves chat links plain and is never asked.
  await render('Opened #143.', true, []);
  expect(link('#143').querySelector('.pr-reference-dot')).toBeNull();
  expect(observed.has(link('#143'))).toBe(false);
  await hover(link('#143'));
  expect(card()).toBeNull();
  expect(reads()).toEqual([]);
});

it('names the repository of a link whose text does not in its label and card, not after it', async () => {
  answer((url) => record(Number(url.split('/').pop())));
  /** Everything the link draws after its text: only the status dot. */
  const after = (text: string) =>
    [...link(text).children].filter((child) => !child.classList.contains('pr-reference-dot'));
  const label = async (text: string) => {
    await hover(link(text));
    return card()?.querySelector('.pr-preview-label')?.textContent;
  };
  await render('Opened #145.');
  expect(after('#145')).toEqual([]);
  expect(link('#145').getAttribute('aria-label')).toBe('#145 (acme/app#145)');
  expect(await label('#145')).toBe('acme/app#145');
  await render(
    '[hardware#12](https://github.com/acme/hardware/pull/12) and [#13](https://github.com/acme/hardware/pull/13).',
  );
  expect(after('#13')).toEqual([]);
  expect(link('#13').getAttribute('aria-label')).toBe('#13 (acme/hardware#13)');
  await act(async () => link('#13').click());
  expect(openUrl).toHaveBeenCalledWith('https://github.com/acme/hardware/pull/13');
  expect(await label('#13')).toBe('acme/hardware#13');
  // A text that names the repository needs no more; one that only contains its letters does.
  expect(link('hardware#12').getAttribute('aria-label')).toBeNull();
  await render('[apply #146](https://github.com/acme/app/pull/146)');
  expect(link('apply #146').getAttribute('aria-label')).toBe('apply #146 (acme/app#146)');
});

it('mounts the PR preview card inside an open modal dialog so its actions stay interactive', async () => {
  vi.mocked(invoke).mockResolvedValue({ pr: record(144) });
  await act(async () =>
    root.render(
      <DaemonCapabilities value={['pr_preview']}>
        <ChatMarkdown value>
          <dialog open>
            <Markdown text="See #144" repoUrl={repoUrl} prs={knownPrs([])} listed={[]} />
          </dialog>
        </ChatMarkdown>
      </DaemonCapabilities>,
    ),
  );
  const dialog = container.querySelector<HTMLDialogElement>('dialog[open]')!;
  const prLink = link('#144');
  await onScreen([prLink]);
  await hover(prLink);
  expect(dialog.querySelector('.pr-preview')).not.toBeNull();
  expect(document.body.querySelector(':scope > .pr-preview')).toBeNull();
});
