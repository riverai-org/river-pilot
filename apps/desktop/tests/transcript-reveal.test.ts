// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { revealTranscriptItem } from '../src/transcriptAnchor';

let scroller: HTMLDivElement;
let scrolled: Element[];

beforeEach(() => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  scrolled = [];
  Element.prototype.scrollIntoView = vi.fn(function (this: Element) {
    scrolled.push(this);
  });
  scroller = document.createElement('div');
  document.body.append(scroller);
});

afterEach(() => {
  scroller.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

/**
 * A folded span that renders its items only once it opens, as the
 * transcript's spans do. Like them, it takes its first item's ID.
 */
function foldedBlock(content: string, items = ['call-1', 'call-2']) {
  scroller.innerHTML = `<details class="work-block collapsed-updates" data-item-id="${items[0]}" data-scroll-items="${items.join(' ')}"><summary>2 events</summary></details>`;
  const block = scroller.querySelector('details')!;
  block.addEventListener('toggle', () => {
    if (block.open && !block.querySelector('.work-content')) {
      block.insertAdjacentHTML('beforeend', `<div class="work-content">${content}</div>`);
    }
  });
  return block;
}

async function rendered() {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

it('opens a folded block and the group around a matched call, then shows that call', async () => {
  const block = foldedBlock(
    `<details class="tool-group"><summary>Explored</summary>
       <details class="tool-line" data-call-id="call-1"><summary>Read</summary></details>
       <details class="tool-line" data-call-id="call-2"><summary>Read</summary></details>
     </details>`,
  );
  revealTranscriptItem(scroller, 'call-2');
  expect(block.open).toBe(true);
  expect(block.classList.contains('search-revealed')).toBe(true);

  await rendered();
  const call = scroller.querySelector<HTMLDetailsElement>('[data-call-id="call-2"]')!;
  expect(call.open).toBe(true);
  expect(call.parentElement).toBeInstanceOf(HTMLDetailsElement);
  expect((call.parentElement as HTMLDetailsElement).open).toBe(true);
  expect(scroller.querySelector<HTMLDetailsElement>('[data-call-id="call-1"]')!.open).toBe(false);
  expect(scrolled).toEqual([call]);
  expect(call.classList.contains('search-revealed')).toBe(true);
  expect(block.classList.contains('search-revealed')).toBe(false);
});

it('opens the block for its first call, which shares the block ID', async () => {
  const block = foldedBlock(
    `<details class="tool-line" data-call-id="call-1"><summary>Read</summary></details>`,
  );
  revealTranscriptItem(scroller, 'call-1');
  expect(block.open).toBe(true);
  await rendered();
  const call = scroller.querySelector<HTMLDetailsElement>('[data-call-id="call-1"]')!;
  expect(call.open).toBe(true);
  expect(scrolled).toEqual([call]);
  expect(call.classList.contains('search-revealed')).toBe(true);
});

it.each([
  {
    call: 'a command',
    markup: `<div class="run-block" data-call-id="call-2"><button aria-expanded="false">Run</button></div>`,
  },
  {
    call: 'a pull request call',
    markup: `<div class="pr-tool-line" data-call-id="call-2"><div class="pr-tool-header"><button aria-expanded="false">Checked</button><a href="#">#1</a></div></div>`,
  },
])('expands the output toggle of $call', async ({ markup }) => {
  foldedBlock(markup);
  const clicks = vi.fn();
  scroller.addEventListener('click', clicks);
  revealTranscriptItem(scroller, 'call-2');
  await rendered();
  expect(clicks).toHaveBeenCalledOnce();
  expect(clicks.mock.calls[0][0].target).toBe(scroller.querySelector('[aria-expanded]'));
  expect(scrolled).toEqual([scroller.querySelector('[data-call-id="call-2"]')]);
});

it('opens a span and shows a folded message below its calls, not the span', async () => {
  const calls = Array.from(
    { length: 6 },
    (_, index) => `<div class="run-block" data-call-id="call-${index}"></div>`,
  ).join('');
  const block = foldedBlock(
    `<article class="message tool">${calls}</article>
     <article class="message recovery" data-item-id="notice"><details><summary>Resumed</summary></details></article>
     <article class="message peer" data-item-id="digest-1" data-scroll-items="digest-1 digest-2"></article>`,
    ['call-0', 'notice', 'digest-1', 'digest-2'],
  );
  revealTranscriptItem(scroller, 'notice');
  expect(block.open).toBe(true);
  await rendered();
  const notice = scroller.querySelector('[data-item-id="notice"]')!;
  expect(scrolled).toEqual([notice]);
  expect(notice.classList.contains('search-revealed')).toBe(true);
  expect(block.classList.contains('search-revealed')).toBe(false);

  // A later arrival grouped into one peer row shows that row.
  revealTranscriptItem(scroller, 'digest-2');
  const digests = scroller.querySelector('[data-item-id="digest-1"]')!;
  expect(scrolled).toEqual([notice, digests]);
  expect(digests.classList.contains('search-revealed')).toBe(true);
});

it('highlights a message row directly and stops waiting on cleanup', async () => {
  scroller.innerHTML = `<article data-item-id="message"></article>`;
  revealTranscriptItem(scroller, 'message');
  expect(scroller.querySelector('article')!.classList.contains('search-revealed')).toBe(true);

  foldedBlock(`<details data-call-id="call-2"><summary>Read</summary></details>`);
  const stop = revealTranscriptItem(scroller, 'call-2');
  stop();
  await rendered();
  expect(scrolled).toEqual([]);
});
