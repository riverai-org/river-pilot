// @vitest-environment node
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { deliverPagePreview, onPreviewSwipe } from '../src/pagePreview';

/** The real isolated-world script of `page_preview.rs`, run in a page of `contentType`. */
function frame(html: string, contentType = 'text/html') {
  const rs = fs.readFileSync(
    path.resolve(import.meta.dirname, '../src-tauri/src/page_preview.rs'),
    'utf8',
  );
  const script = /const PREVIEW_WORLD_SCRIPT_TEMPLATE: &str = r#"([\s\S]*?)"#;/
    .exec(rs)![1]
    .replace('__RIVER_PILOT_PAGE_SCHEME__', 'river-pilot-page');
  const { JSDOM } = createRequire(import.meta.url)('jsdom') as {
    JSDOM: new (
      html: string,
      options: { url: string; runScripts: 'outside-only' },
    ) => { window: Window & { eval(code: string): unknown; close(): void } };
  };
  const dom = new JSDOM(html, {
    url: 'river-pilot-page://session-1/__riverPilot_index__.html',
    runScripts: 'outside-only',
  });
  // jsdom loads no PDF: the document says it is one, as WebKit's does.
  Object.defineProperty(dom.window.document, 'contentType', { value: contentType });
  const win = dom.window as unknown as {
    webkit: unknown;
    performance: { now(): number };
    EventTarget: typeof EventTarget;
  };
  const sent: Record<string, unknown>[] = [];
  win.webkit = {
    messageHandlers: {
      riverPilotPreview: { postMessage: (raw: string) => sent.push(JSON.parse(raw)) },
    },
  };
  let time = 0;
  win.performance.now = () => time;
  /** What the script listens for on the window, to call with events jsdom cannot make trusted. */
  const heard = new Map<string, (event: unknown) => void>();
  const add = win.EventTarget.prototype.addEventListener;
  win.EventTarget.prototype.addEventListener = function (
    this: EventTarget,
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ) {
    if (this === (dom.window as unknown) && typeof listener === 'function')
      heard.set(type, listener as (event: unknown) => void);
    return add.call(this, type, listener, options);
  };
  dom.window.eval(script);
  /** One swipe: `steps` wheel events 16 ms apart, after a pause. */
  const swipe = (
    total: number,
    patch: Record<string, unknown> = {},
    target: unknown = dom.window.document.body,
  ) => {
    time += 1_000;
    for (let index = 0; index < 10; index++) {
      time += 16;
      heard.get('wheel')?.({
        isTrusted: true,
        deltaX: total / 10,
        deltaY: 0,
        deltaMode: 0,
        ctrlKey: false,
        defaultPrevented: false,
        target,
        ...patch,
      });
    }
  };
  return { dom, sent, swipe, heard, hasWheel: () => heard.has('wheel') };
}

const swipes = (sent: Record<string, unknown>[]) => sent.filter((each) => each.kind === 'swipe');

let close: (() => void) | undefined;
afterEach(() => close?.());

describe('a swipe over a preview frame', () => {
  it('tells the window to go Back or Forward, once per swipe', () => {
    const { dom, sent, swipe } = frame('<!doctype html><body><p>Page</p></body>');
    close = () => dom.window.close();
    swipe(-300);
    swipe(300);
    expect(swipes(sent)).toEqual([
      { kind: 'swipe', session: 'session-1', back: true },
      { kind: 'swipe', session: 'session-1', back: false },
    ]);
  });

  it('ignores a page script’s own wheel events, vertical scrolls and pinches', () => {
    const { dom, sent, swipe } = frame('<!doctype html><body><p>Page</p></body>');
    close = () => dom.window.close();
    swipe(-300, { isTrusted: false });
    swipe(-300, { deltaY: 400 });
    swipe(-300, { ctrlKey: true });
    swipe(-300, { defaultPrevented: true });
    expect(swipes(sent)).toEqual([]);
  });

  it('leaves the swipe to something in the page that can scroll sideways', () => {
    const { dom, sent, swipe } = frame(
      '<!doctype html><body><div id="wide" style="overflow-x: auto"><span id="cell">Cell</span></div></body>',
    );
    close = () => dom.window.close();
    const wide = dom.window.document.getElementById('wide')!;
    Object.defineProperties(wide, {
      scrollWidth: { value: 400 },
      clientWidth: { value: 200 },
      scrollLeft: { value: 0 },
    });
    const cell = dom.window.document.getElementById('cell');
    // At its left edge it scrolls right (fingers left); fingers right reach past its edge.
    swipe(300, {}, cell);
    expect(swipes(sent)).toEqual([]);
    swipe(-300, {}, cell);
    expect(swipes(sent)).toEqual([{ kind: 'swipe', session: 'session-1', back: true }]);
  });

  it('watches a PDF too, which the rest of the script leaves alone', () => {
    const { dom, sent, swipe, hasWheel } = frame('<!doctype html><body></body>', 'application/pdf');
    close = () => dom.window.close();
    expect(hasWheel()).toBe(true);
    swipe(-300);
    expect(sent).toEqual([{ kind: 'swipe', session: 'session-1', back: true }]);
  });
});

describe('the window', () => {
  it('hears a swipe from any preview, as the app checked its session', () => {
    const heard: boolean[] = [];
    const stop = onPreviewSwipe((back) => heard.push(back));
    expect(deliverPagePreview({ kind: 'swipe', session: 'pdf-session', back: true })).toBe(true);
    stop();
    deliverPagePreview({ kind: 'swipe', session: 'pdf-session', back: false });
    expect(heard).toEqual([true]);
  });
});

describe('the scroll of a preview frame', () => {
  /** A page `height` tall in a 400px frame, laid out by hand as jsdom lays nothing out. */
  function page(height: number) {
    const { dom, sent, heard } = frame('<!doctype html><body><p>Page</p></body>');
    close = () => dom.window.close();
    let tall = height;
    const win = dom.window as unknown as Record<string, unknown>;
    win.scrollY = 0;
    const scroll = (top: number) => {
      const next = Math.max(0, Math.min(top, tall - 400));
      if (next === win.scrollY) return;
      win.scrollY = next;
      setTimeout(() => heard.get('scroll')!({ isTrusted: true }));
    };
    win.scrollTo = ({ top }: { top: number }) => scroll(top);
    return {
      scroll,
      top: () => win.scrollY,
      /** More to scroll to, with no element of the page resized: its root has a fixed height. */
      grow(next: number) {
        tall = next;
        vi.advanceTimersByTime(100);
      },
      restore: (top: number, source: unknown = win.parent) =>
        heard.get('message')!({
          isTrusted: true,
          source,
          data: { type: 'river-pilot.scroll', top },
        }),
      reports: () => sent.filter((each) => each.kind === 'scroll'),
    };
  }

  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('tells the window where the user scrolls to, once for a burst of events', () => {
    const { scroll, reports } = page(5000);
    for (let top = 10; top <= 900; top += 10) scroll(top);
    vi.advanceTimersByTime(90);
    expect(reports()).toEqual([]);
    vi.advanceTimersByTime(20);
    expect(reports()).toEqual([{ kind: 'scroll', session: 'session-1', top: 900 }]);
  });

  it('returns to the place the window sends as the page grows, and never reports a shorter one', () => {
    const { grow, restore, reports, top } = page(1000);
    restore(1800);
    expect(top()).toBe(600);
    vi.advanceTimersByTime(100);
    expect(reports()).toEqual([]);
    grow(5000);
    expect(top()).toBe(1800);
  });

  it('stays where the user scrolls while the page still grows', () => {
    const { grow, restore, reports, scroll, top } = page(1000);
    restore(1800);
    vi.advanceTimersByTime(1);
    scroll(200);
    vi.advanceTimersByTime(1);
    grow(5000);
    expect(top()).toBe(200);
    vi.advanceTimersByTime(100);
    expect(reports()).toEqual([{ kind: 'scroll', session: 'session-1', top: 200 }]);
  });

  it('never pulls back a scroll whose event has not come yet', () => {
    const { restore, scroll, top } = page(1000);
    restore(1800);
    vi.advanceTimersByTime(99);
    scroll(200);
    vi.advanceTimersByTime(1);
    expect(top()).toBe(200);
  });

  it('stops waiting for a page that stays short, so later growth moves nothing', () => {
    const { grow, restore, reports, top } = page(1000);
    restore(1800);
    vi.advanceTimersByTime(10_000);
    grow(5000);
    expect(top()).toBe(600);
    expect(reports()).toEqual([]);
  });

  it('takes a place only from the window', () => {
    const { restore, top } = page(5000);
    restore(1800, {});
    expect(top()).toBe(0);
  });
});
