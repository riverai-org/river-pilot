// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  answerFind,
  collectText,
  findOffsets,
  findPattern,
  findSession,
  MATCH_LIMIT,
  nearestMatch,
  SEARCH_TIMEOUT_MS,
  textMatcher,
  textRange,
  type FindRequest,
  type FindView,
} from '../src/findInChat';

function page(html: string) {
  const root = document.createElement('div');
  root.innerHTML = html;
  document.body.replaceChildren(root);
  return root;
}

/** The text of each match of `query` in `html`, as the page's ranges hold it. */
function matches(html: string, query: string, options = { regex: false, matchCase: false }) {
  const index = collectText(page(html));
  const { offsets } = findOffsets(index.text, findPattern(query, options));
  const found: string[] = [];
  for (let at = 0; at < offsets.length; at += 2)
    found.push(textRange(index, offsets[at], offsets[at + 1])!.toString());
  return found;
}

describe('find in conversation', () => {
  it('matches typed text literally and ignores case unless asked', () => {
    expect(matches('<p>a.b axb A.B</p>', 'a.b')).toEqual(['a.b', 'A.B']);
    expect(matches('<p>a.b axb A.B</p>', 'a.b', { regex: false, matchCase: true })).toEqual([
      'a.b',
    ]);
    expect(matches('<p>cost (USD) $5</p>', '(usd) $')).toEqual(['(USD) $']);
  });

  it('matches regular expressions, with ^ and $ at each block', () => {
    const regex = { regex: true, matchCase: false };
    expect(matches('<p>error 404 and error 500</p>', 'error \\d+', regex)).toEqual([
      'error 404',
      'error 500',
    ]);
    expect(matches('<p>alpha one</p><p>alpha two</p>', '^alpha \\w+$', regex)).toEqual([
      'alpha one',
      'alpha two',
    ]);
    expect(() => findPattern('(unclosed', regex)).toThrow(SyntaxError);
  });

  it('matches across inline formatting but not across blocks', () => {
    expect(matches('<p>run <strong>the</strong> <code>tests</code> now</p>', 'the tests')).toEqual([
      'the tests',
    ]);
    expect(matches('<p>foo</p><p>bar</p>', 'foobar')).toEqual([]);
    expect(matches('<ul><li>foo</li><li>bar</li></ul>', 'foobar')).toEqual([]);
    expect(matches('<p>foo<br>bar</p>', 'foobar')).toEqual([]);
    expect(matches('<div><p>foo</p>bar</div>', 'foobar')).toEqual([]);
    // A flex item, such as an answer under its question, is a block whatever its tag.
    const chip =
      '<div><small style="display: block">Proceed?</small><span style="display: block">Yes</span></div>';
    expect(matches(chip, '^Yes$', { regex: true, matchCase: false })).toEqual(['Yes']);
    expect(matches(chip, 'Proceed?Yes')).toEqual([]);
    const code = '<pre><code style="display: block"><span>const</span> value = 1;</code></pre>';
    expect(matches(code, 'const value')).toEqual(['const value']);
    expect(
      matches('<p>a <span style="display: inline-block">chip</span> b</p>', 'a chip b'),
    ).toEqual(['a chip b']);
  });

  it('never matches a regular expression across blocks or lines', () => {
    const regex = { regex: true, matchCase: false };
    expect(matches('<p>foo</p><p>bar</p>', 'foo\\s+bar', regex)).toEqual([]);
    expect(matches('<ul><li>foo</li><li>bar</li></ul>', 'foo.*bar', regex)).toEqual([]);
    expect(matches('<p>foo</p><p>bar</p>', '\\n', regex)).toEqual([]);
    expect(matches('<p>foo</p><p>bar</p>', '\\s', regex)).toEqual([]);
    expect(matches('<pre>one\ntwo</pre>', 'one\\ntwo', regex)).toEqual([]);
    expect(matches('<pre>one\ntwo</pre>', '^two$', regex)).toEqual(['two']);
    expect(findOffsets('ab\ncd', /^c/g)).toEqual({ offsets: [3, 4], more: false });
  });

  it('matches whitespace as the page lays it out', () => {
    expect(matches('<p>run  the tests</p>', 'run the tests')).toEqual(['run  the tests']);
    expect(matches('<p>soft\nwrapped line</p>', 'soft wrapped')).toEqual(['soft\nwrapped']);
    expect(matches('<p>foo <b> bar</b></p>', 'foo bar')).toEqual(['foo  bar']);
    expect(matches('<p>\n  hello</p>', '^hello', { regex: true, matchCase: false })).toEqual([
      'hello',
    ]);
    const regex = { regex: true, matchCase: false };
    expect(matches('<p>hello </p>', '^hello$', regex)).toEqual(['hello']);
    expect(matches('<p>hello <br>world</p>', '^hello$', regex)).toEqual(['hello']);
    expect(matches('<p>hello <b> </b></p><p>next</p>', 'hello\\s*$', regex)).toEqual(['hello']);
    expect(matches('<p>hello <b>world</b></p>', 'hello world')).toEqual(['hello world']);
    expect(matches('<pre>kept </pre>', 'kept $', regex)).toEqual(['kept ']);
    expect(matches('<pre>a  b</pre>', 'a b')).toEqual([]);
    expect(matches('<pre>a  b</pre>', 'a  b')).toEqual(['a  b']);
    const lines = '<div style="white-space: pre-line">one  two\nthree</div>';
    expect(matches(lines, 'one two')).toEqual(['one  two']);
    expect(matches(lines, 'two three')).toEqual([]);
    expect(matches(lines, '^three$', { regex: true, matchCase: false })).toEqual(['three']);
  });

  it('reads only text on the page', () => {
    const html = [
      '<details><summary>needle in summary</summary><p>needle folded</p></details>',
      '<details open><summary>open</summary><p>needle shown</p></details>',
      '<p hidden>needle hidden</p>',
      '<textarea>needle typed</textarea>',
      '<p data-find-skip>needle skipped</p>',
      '<svg><text>needle drawn</text></svg>',
    ].join('');
    expect(matches(html, 'needle \\w+', { regex: true, matchCase: false })).toEqual([
      'needle in',
      'needle shown',
    ]);
  });

  it('starts at the first match that shows whole, else the first that ends below the bar', () => {
    const places = [0, 95, 100, 200].map((top) => ({ top, bottom: top + 10, out: false }));
    // The match at 95 straddles the bar's edge at 100; the next shows whole.
    expect(nearestMatch(places, 100, 300)).toBe(2);
    expect(nearestMatch(places, 0, 50)).toBe(0);
    // None shows whole: the one straddling the edge, not one far below.
    const far = [115, 100_000].map((top) => ({ top, bottom: top + 10, out: false }));
    expect(nearestMatch(far, 120, 200)).toBe(0);
    // One scrolled out of an output it sits in does not show.
    const out = [{ top: 130, bottom: 140, out: true }, places[3]];
    expect(nearestMatch(out, 120, 300)).toBe(1);
    // Past them all, the last.
    expect(nearestMatch(places, 500, 600)).toBe(3);
  });

  it('skips empty matches and stops at the limit', () => {
    expect(findOffsets('axxbx', /x*/g)).toEqual({ offsets: [1, 3, 4, 5], more: false });
    expect(findOffsets('aaaa', /a/g, 3)).toEqual({ offsets: [0, 1, 1, 2, 2, 3], more: true });
    expect(findOffsets('aaa', /a/g, 3)).toEqual({ offsets: [0, 1, 1, 2, 2, 3], more: false });
  });
});

/** The find worker, answering in this thread once `release` is called. */
class HeldWorker {
  static held: (() => void)[] = [];
  static made: HeldWorker[] = [];
  /** Every message sent to a worker, as JSON. */
  static sent: string[] = [];
  onmessage?: (event: { data: unknown }) => void;
  texts: ReadonlyMap<number, string> = new Map();
  terminated = false;
  constructor() {
    HeldWorker.made.push(this);
  }
  postMessage(data: FindRequest) {
    HeldWorker.sent.push(JSON.stringify(data));
    const answer = answerFind(data, this.texts);
    this.texts = answer.held;
    const result = { id: data.id, found: answer.found };
    HeldWorker.held.push(() => {
      if (!this.terminated) this.onmessage?.({ data: result });
    });
  }
  terminate() {
    this.terminated = true;
  }
}

/**
 * Runs `step` each time a search pauses between slices, as it posts the
 * message its next slice waits on: what other tasks do meanwhile.
 */
function atPause(step: () => void) {
  const post = MessagePort.prototype.postMessage;
  vi.spyOn(MessagePort.prototype, 'postMessage').mockImplementation(function (
    this: MessagePort,
    ...message: Parameters<MessagePort['postMessage']>
  ) {
    step();
    return post.apply(this, message);
  });
}

/** Answers every search sent so far, and lets their sessions finish. */
async function release() {
  for (let round = 0; round < 10; round++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    HeldWorker.held.splice(0).forEach((answer) => answer());
  }
}

describe('find session', () => {
  const view: FindView = { viewport: document.createElement('div'), cover: () => 0 };
  beforeEach(() => {
    vi.stubGlobal('Worker', HeldWorker);
    // jsdom lays nothing out: every element shows, at the origin.
    Element.prototype.checkVisibility = () => true;
    Range.prototype.getBoundingClientRect = () => new DOMRect();
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    vi.useRealTimers();
    HeldWorker.held = [];
    HeldWorker.made = [];
    HeldWorker.sent = [];
  });

  it('stops a search that runs too long, and searches again in a new worker', async () => {
    vi.useFakeTimers();
    const rows = [{ key: 1, index: collectText(page('<p>needle</p>')) }];
    const matcher = textMatcher();
    const slow = matcher.find(/needle/g, rows);
    vi.advanceTimersByTime(SEARCH_TIMEOUT_MS);
    expect(await slow).toEqual({ error: 'Too slow to match' });
    expect(HeldWorker.made.map((worker) => worker.terminated)).toEqual([true]);
    const again = matcher.find(/needle/g, rows);
    HeldWorker.held.splice(-1).forEach((answer) => answer());
    expect(await again).toEqual([{ offsets: [0, 6], more: false }]);
    expect(HeldWorker.made).toHaveLength(2);
  });

  it('stops a search a newer one replaces', async () => {
    const rows = [{ key: 1, index: collectText(page('<p>needle</p>')) }];
    const matcher = textMatcher();
    const replaced = matcher.find(/need/g, rows);
    const newer = matcher.find(/needle/g, rows);
    expect(await replaced).toBeNull();
    expect(HeldWorker.made[0].terminated).toBe(true);
    HeldWorker.held.splice(-1).forEach((answer) => answer());
    expect(await newer).toEqual([{ offsets: [0, 6], more: false }]);
  });

  it('sends the worker only the text of rows it does not hold', async () => {
    const [one, two] = ['<p>alpha needle</p>', '<p>beta needle</p>'].map((html, at) => ({
      key: at + 1,
      index: collectText(page(html)),
    }));
    const matcher = textMatcher();
    const first = matcher.find(/needle/g, [one, two]);
    HeldWorker.held.splice(0).forEach((answer) => answer());
    await first;
    const again = matcher.find(/alpha/g, [one, two]);
    HeldWorker.held.splice(0).forEach((answer) => answer());
    expect(await again).toEqual([
      { offsets: [0, 5], more: false },
      { offsets: [], more: false },
    ]);
    expect(HeldWorker.sent[1]).not.toContain('needle');
  });

  it('drops a match whose text changed before the worker answered', async () => {
    const root = page('<p>alpha target omega</p>');
    const session = findSession();
    const searched = session.search(
      root,
      findPattern('target', { regex: false, matchCase: false }),
      view,
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    const text = root.querySelector('p')!.firstChild as Text;
    text.data = 'totally different contents';
    session.changed(root, [{ target: text } as unknown as MutationRecord]);
    await release();
    expect(await searched).toEqual({ count: 0, current: -1, more: false });
  });

  it('drops a match that text arrived inside before the worker answered', async () => {
    const root = page('<p><b>tar</b><i>get</i></p>');
    const session = findSession();
    const searched = session.search(
      root,
      findPattern('target', { regex: false, matchCase: false }),
      view,
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    const inserted = document.createTextNode('!!!');
    root.querySelector('i')!.before(inserted);
    session.changed(root, [{ target: inserted.parentNode } as unknown as MutationRecord]);
    await release();
    expect(await searched).toEqual({ count: 0, current: -1, more: false });
  });

  it('keeps the selected match when its node grows before the worker answers', async () => {
    const root = page('<p>target and target and target</p>');
    const session = findSession();
    const pattern = findPattern('target', { regex: false, matchCase: false });
    const first = session.search(root, pattern, view);
    await release();
    expect(await first).toMatchObject({ count: 3 });
    expect(session.step(-1, view)).toBe(1);
    const text = root.querySelector('p')!.firstChild as Text;
    session.changed(root, [{ target: text } as unknown as MutationRecord]);
    const again = session.search(root, pattern, view);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(HeldWorker.held).toHaveLength(1);
    text.nodeValue = `${text.data} and more`;
    session.changed(root, [{ target: text } as unknown as MutationRecord]);
    await release();
    expect(await again).toEqual({ count: 3, current: 1, more: false });
  });

  it('marks whole matches when a reply streams into them between measuring slices', async () => {
    const root = page('<p>target and target and target</p>');
    const text = root.querySelector('p')!.firstChild as Text;
    const timeout = globalThis.setTimeout;
    const wait = () => new Promise((resolve) => timeout(resolve, 0));
    const marks = new Map<string, Set<Range>>();
    vi.stubGlobal('CSS', { highlights: marks });
    vi.stubGlobal('Highlight', class extends Set<Range> {});
    // Every reading of the clock is 5 ms on, so measuring pauses after each match.
    let now = 0;
    vi.spyOn(performance, 'now').mockImplementation(() => (now += 5));
    let streamed = false;
    let measuring = false;
    atPause(() => {
      if (measuring && !streamed) {
        streamed = true;
        text.nodeValue = `${text.data} and more`;
      }
    });
    const session = findSession();
    const searched = session.search(
      root,
      findPattern('target', { regex: false, matchCase: false }),
      view,
    );
    while (!HeldWorker.held.length) await wait();
    measuring = true;
    HeldWorker.held.splice(0).forEach((answer) => answer());
    for (let round = 0; round < 20; round++) await wait();
    expect(await searched).toMatchObject({ count: 3 });
    expect(streamed).toBe(true);
    expect([...marks.get('chat-find')!].map(String)).toEqual(['target', 'target', 'target']);
    expect([...marks.get('chat-find-current')!].map(String)).toEqual(['target']);
    vi.restoreAllMocks();
  });

  it('keeps the ranges measured before a pause that nothing moved since', async () => {
    const root = page('<p>target and target</p><p>and target</p>');
    const timeout = globalThis.setTimeout;
    const wait = () => new Promise((resolve) => timeout(resolve, 0));
    // Every reading of the clock is 5 ms on, so measuring pauses after each match.
    let now = 0;
    vi.spyOn(performance, 'now').mockImplementation(() => (now += 5));
    let measuring = false;
    let pauses = 0;
    atPause(() => {
      if (measuring) pauses++;
    });
    const session = findSession();
    const searched = session.search(
      root,
      findPattern('target', { regex: false, matchCase: false }),
      view,
    );
    while (!HeldWorker.held.length) await wait();
    measuring = true;
    const made = vi.spyOn(document, 'createRange');
    HeldWorker.held.splice(0).forEach((answer) => answer());
    for (let round = 0; round < 20; round++) await wait();
    expect(await searched).toMatchObject({ count: 3 });
    expect(pauses).toBeGreaterThan(1);
    // One range a match, measured once: none built again before marking.
    expect(made).toHaveBeenCalledTimes(3);
    vi.restoreAllMocks();
  });

  // A range that kept its boundaries is kept, so a change that leaves them
  // where they were is caught by the row it changed, as the bar's mutation
  // observer reports it (`changed`).
  it.each([
    [
      'rewritten inside, as long as it was',
      '<p>target and target and target</p>',
      2,
      (root: Element) => (root.querySelector('p')!.firstChild as Text).replaceData(1, 4, 'arxe'),
    ],
    [
      'split by text arriving between its nodes',
      '<p>tar<b>get</b> and target and target and target</p>',
      3,
      (root: Element) => {
        const p = root.querySelector('p')!;
        p.insertBefore(document.createTextNode('x'), p.querySelector('b'));
      },
    ],
  ])(
    'drops a match %s while a search paused',
    async (_, html, count, change: (root: Element) => void) => {
      const root = page(html);
      const timeout = globalThis.setTimeout;
      const wait = () => new Promise((resolve) => timeout(resolve, 0));
      // Every reading of the clock is 5 ms on, so measuring pauses after each match.
      let now = 0;
      vi.spyOn(performance, 'now').mockImplementation(() => (now += 5));
      let changed = false;
      const session = findSession();
      // At the first pause after the first match has its range.
      const made = vi.spyOn(document, 'createRange');
      atPause(() => {
        if (!made.mock.calls.length || changed) return;
        changed = true;
        change(root);
        session.changed(root, [{ target: root.querySelector('p')! } as unknown as MutationRecord]);
      });
      const searched = session.search(
        root,
        findPattern('target', { regex: false, matchCase: false }),
        view,
      );
      while (!HeldWorker.held.length) await wait();
      HeldWorker.held.splice(0).forEach((answer) => answer());
      for (let round = 0; round < 20; round++) await wait();
      expect(changed).toBe(true);
      expect(await searched).toMatchObject({ count });
      vi.restoreAllMocks();
    },
  );

  it('searches and measures again only the row that changed, keeping the ranges of the rest', async () => {
    const marks = new Map<string, Set<Range>>();
    vi.stubGlobal('CSS', { highlights: marks });
    vi.stubGlobal('Highlight', class extends Set<Range> {});
    const root = page('<p>alpha needle</p><p>beta needle</p>');
    const session = findSession();
    const pattern = findPattern('needle', { regex: false, matchCase: false });
    const first = session.search(root, pattern, view);
    await release();
    expect(await first).toMatchObject({ count: 2 });
    const marked = (row: Element) =>
      [...marks.get('chat-find')!].filter((range) => row.contains(range.startContainer));
    const [alpha] = marked(root.children[0]);
    const [beta] = marked(root.children[1]);
    const text = root.children[1].firstChild as Text;
    text.data = 'beta needle and needle';
    session.changed(root, [{ target: text } as unknown as MutationRecord]);
    HeldWorker.sent = [];
    const measured = vi.spyOn(Range.prototype, 'getBoundingClientRect');
    const again = session.search(root, pattern, view);
    await release();
    expect(await again).toMatchObject({ count: 3 });
    expect(HeldWorker.sent).toHaveLength(1);
    expect(HeldWorker.sent[0]).toContain('beta needle and needle');
    expect(HeldWorker.sent[0]).not.toContain('alpha');
    expect(measured).toHaveBeenCalledTimes(2);
    expect(marked(root.children[0])).toEqual([alpha]);
    expect(marked(root.children[1])).not.toContain(beta);
    expect(marked(root.children[1]).map(String)).toEqual(['needle', 'needle']);
  });

  it('measures a row again that scrolled inside while a search paused', async () => {
    const root = page('<p>alpha needle</p><p>beta needle</p>');
    const timeout = globalThis.setTimeout;
    const wait = () => new Promise((resolve) => timeout(resolve, 0));
    // Every reading of the clock is 5 ms on, so measuring pauses after each match.
    let now = 0;
    vi.spyOn(performance, 'now').mockImplementation(() => (now += 5));
    let measuring = false;
    let scrolled = false;
    const session = findSession();
    atPause(() => {
      if (measuring && !scrolled) {
        scrolled = true;
        session.moved(root, root.children[0].firstChild!);
      }
    });
    const pattern = findPattern('needle', { regex: false, matchCase: false });
    const first = session.search(root, pattern, view);
    while (!HeldWorker.held.length) await wait();
    measuring = true;
    HeldWorker.held.splice(0).forEach((answer) => answer());
    for (let round = 0; round < 20; round++) await wait();
    expect(await first).toMatchObject({ count: 2 });
    expect(scrolled).toBe(true);
    vi.restoreAllMocks();
    const measured = vi.spyOn(Range.prototype, 'getBoundingClientRect');
    const again = session.search(root, pattern, view);
    await release();
    expect(await again).toMatchObject({ count: 2 });
    expect(measured).toHaveBeenCalledOnce();
    const [range] = measured.mock.contexts as Range[];
    expect(root.children[0].contains(range.startContainer)).toBe(true);
  });

  it('places matches anew once restyling shows them inside an unchanged row', async () => {
    const marks = new Map<string, Set<Range>>();
    vi.stubGlobal('CSS', { highlights: marks });
    vi.stubGlobal('Highlight', class extends Set<Range> {});
    const root = page(
      '<div><div class="wrap" style="overflow-x: hidden">needle <span>needle</span></div></div>',
    );
    const wrap = root.querySelector('.wrap') as HTMLElement;
    // The wrapper is narrower than its row and cuts off the second needle, to its right.
    const box = function (this: Element) {
      return this === wrap ? new DOMRect(0, 0, 50, 10) : new DOMRect(0, 0, 100, 10);
    };
    const place = function (this: Range) {
      const clipped = this.startContainer.parentElement?.localName === 'span';
      return new DOMRect(clipped ? 60 : 0, 0, 10, 10);
    };
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(box);
    vi.spyOn(Range.prototype, 'getBoundingClientRect').mockImplementation(place);
    const session = findSession();
    const pattern = findPattern('needle', { regex: false, matchCase: false });
    const search = async () => {
      const searched = session.search(root, pattern, view);
      await release();
      return searched;
    };
    expect(await search()).toMatchObject({ count: 1 });
    wrap.style.overflowX = 'visible';
    // The row's box is the same, so its places stand until a restyle is noted.
    expect(await search()).toMatchObject({ count: 1 });
    session.restyled();
    expect(await search()).toMatchObject({ count: 2 });
    const marked = [...marks.get('chat-find')!].map((range) => range.startContainer.parentElement);
    expect(marked).toContain(wrap.querySelector('span'));
  });

  it('stops a search of one changed row that runs too long', async () => {
    const root = page('<p>alpha needle</p><p>beta needle</p>');
    const session = findSession();
    const pattern = findPattern('needle', { regex: false, matchCase: false });
    const first = session.search(root, pattern, view);
    await release();
    expect(await first).toMatchObject({ count: 2 });
    vi.useFakeTimers();
    const text = root.children[1].firstChild as Text;
    text.data = 'beta needle and needle';
    session.changed(root, [{ target: text } as unknown as MutationRecord]);
    HeldWorker.sent = [];
    const slow = session.search(root, pattern, view);
    for (let turn = 0; turn < 100 && !HeldWorker.sent.length; turn++)
      await vi.advanceTimersByTimeAsync(0);
    expect(HeldWorker.sent).toHaveLength(1);
    expect(HeldWorker.sent[0]).not.toContain('alpha');
    await vi.advanceTimersByTimeAsync(SEARCH_TIMEOUT_MS);
    expect(await slow).toEqual({ error: 'Too slow to match' });
    vi.useRealTimers();
    const again = session.search(root, pattern, view);
    await release();
    expect(await again).toMatchObject({ count: 3 });
  });

  it('stays on the selected match while its text node grows in place', async () => {
    const root = page('<p>target and target and target</p>');
    const session = findSession();
    const pattern = findPattern('target', { regex: false, matchCase: false });
    const first = session.search(root, pattern, view);
    await release();
    expect(await first).toMatchObject({ count: 3 });
    // A new search starts at the last match here, which has no layout.
    expect(session.step(-1, view)).toBe(1);
    const text = root.querySelector('p')!.firstChild as Text;
    text.nodeValue = `${text.data} and more`;
    session.changed(root, [{ target: text } as unknown as MutationRecord]);
    const again = session.search(root, pattern, view);
    await release();
    expect(await again).toEqual({ count: 3, current: 1, more: false });
  });
});

describe('find session past its matches', () => {
  // A <pre data-top> lays its lines out 10 px apart from there, as the chat
  // has scrolled; the chat itself is 100 px tall.
  const viewport = document.createElement('div');
  let scrolled = 0;
  let scrolls = 0;
  Object.defineProperty(viewport, 'scrollTop', {
    get: () => scrolled,
    set: (top: number) => {
      scrolled = top;
      scrolls++;
    },
  });
  Object.defineProperty(viewport, 'clientHeight', { value: 100 });
  const view: FindView = { viewport, cover: () => 0 };
  const pattern = findPattern('needle', { regex: false, matchCase: false });
  const lines = (count: number) => 'needle\n'.repeat(count);
  beforeEach(() => {
    scrolls = 0;
    vi.stubGlobal('Worker', HeldWorker);
    Element.prototype.checkVisibility = () => true;
    Range.prototype.getBoundingClientRect = function () {
      const pre = this.startContainer.parentElement!.closest('[data-top]')!;
      const above = (this.startContainer as Text).data.slice(0, this.startOffset);
      const top = Number(pre.getAttribute('data-top')) + (above.split('\n').length - 1) * 10;
      return new DOMRect(0, top - scrolled, 10, 10);
    };
    Element.prototype.getBoundingClientRect = function () {
      return this === viewport ? new DOMRect(0, 0, 10, 100) : new DOMRect();
    };
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    HeldWorker.held = [];
    HeldWorker.made = [];
    HeldWorker.sent = [];
  });

  it('stays where the reader is, past every match a search cut at the limit kept', async () => {
    const root = page(`<pre data-top="0">${lines(MATCH_LIMIT + 500)}</pre>`);
    scrolled = (MATCH_LIMIT + 400) * 10;
    const session = findSession();
    const searched = session.search(root, pattern, view);
    await release();
    expect(await searched).toEqual({ count: MATCH_LIMIT, current: MATCH_LIMIT - 1, more: true });
    expect(scrolls).toBe(0);
    // Stepping from there goes to the matches it kept.
    expect(session.step(-1, view)).toBe(MATCH_LIMIT - 2);
    expect(scrolls).toBe(1);
  });

  it('counts matches past the limit by row, measuring only rows within it that changed', async () => {
    const html = [
      `<pre data-top="0">${lines(MATCH_LIMIT - 1)}</pre>`,
      `<pre data-top="${MATCH_LIMIT * 10}">${lines(2)}</pre>`,
      `<pre data-top="${(MATCH_LIMIT + 5) * 10}">${lines(1)}</pre>`,
    ].join('');
    const root = page(html);
    scrolled = 0;
    const session = findSession();
    const edit = async (row: number, text: string) => {
      const node = root.children[row].firstChild as Text;
      node.data = text;
      session.changed(root, [{ target: node } as unknown as MutationRecord]);
      HeldWorker.sent = [];
      measured.mockClear();
      const searched = session.search(root, pattern, view);
      await release();
      return searched;
    };
    const measured = vi.spyOn(Range.prototype, 'getBoundingClientRect');
    const first = session.search(root, pattern, view);
    await release();
    expect(await first).toEqual({ count: MATCH_LIMIT, current: 0, more: true });
    // A row changed past the limit is not searched.
    expect(await edit(2, 'nothing\n')).toEqual({ count: MATCH_LIMIT, current: 0, more: true });
    expect(HeldWorker.sent).toEqual([]);
    expect(measured).not.toHaveBeenCalled();
    // With no match past the limit, the count has no `+`.
    expect(await edit(1, lines(1))).toEqual({ count: MATCH_LIMIT, current: 0, more: false });
    expect(measured).toHaveBeenCalledTimes(1);
    // A row losing a match brings one from the row after it within the limit.
    expect(await edit(1, lines(3))).toEqual({ count: MATCH_LIMIT, current: 0, more: true });
    expect(await edit(0, lines(MATCH_LIMIT - 2))).toEqual({
      count: MATCH_LIMIT,
      current: 0,
      more: true,
    });
    expect(measured).toHaveBeenCalledTimes(MATCH_LIMIT);
    expect(await edit(0, lines(MATCH_LIMIT - 4))).toEqual({
      count: MATCH_LIMIT - 1,
      current: 0,
      more: false,
    });
  });

  it('scrolls up to the last match when it found them all', async () => {
    const root = page(`<pre data-top="0">${lines(50)}</pre>`);
    scrolled = 5000;
    const session = findSession();
    const searched = session.search(root, pattern, view);
    await release();
    expect(await searched).toEqual({ count: 50, current: 49, more: false });
    expect(scrolls).toBe(1);
  });

  it('starts at a match straddling the bar when the next is far off screen', async () => {
    const root = page('<pre data-top="115">needle</pre><pre data-top="100000">needle</pre>');
    scrolled = 120;
    const session = findSession();
    const searched = session.search(root, pattern, view);
    await release();
    expect(await searched).toEqual({ count: 2, current: 0, more: false });
    // Shown whole by a short scroll, not a jump to the far match.
    expect(scrolls).toBe(1);
    expect(scrolled).toBeLessThan(120);
  });

  it('starts at a match on screen without scrolling, in a search cut at the limit too', async () => {
    const root = page(`<pre data-top="0">${lines(MATCH_LIMIT + 500)}</pre>`);
    scrolled = 300;
    const session = findSession();
    const searched = session.search(root, pattern, view);
    await release();
    expect(await searched).toEqual({ count: MATCH_LIMIT, current: 30, more: true });
    expect(scrolls).toBe(0);
  });
});
