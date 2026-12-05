// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createNavigation, NAVIGATION_LIMIT, type NavigationView } from '../src/navigation';

let values: Map<string, string>;
const storage = {
  getItem: (key: string) => values.get(key) ?? null,
  setItem: (key: string, value: string) => {
    values.set(key, value);
  },
};
let unbind: (() => void) | undefined;

function open(initial = { thread: 'a' }, capture?: () => NavigationView) {
  unbind?.();
  const navigation = createNavigation(initial, storage, capture);
  unbind = navigation.bind(window);
  return navigation;
}

function traversed(move: () => void) {
  return new Promise<void>((resolve) => {
    window.addEventListener('popstate', () => setTimeout(resolve), { once: true });
    move();
  });
}

function thread(navigation: ReturnType<typeof createNavigation>) {
  return navigation.getState().current.location.thread;
}

function browserIndex() {
  return (window.history.state as { riverPilot?: number } | null)?.riverPilot;
}

beforeEach(() => {
  values = new Map();
  window.history.replaceState(null, '');
});

afterEach(() => {
  unbind?.();
  unbind = undefined;
  vi.restoreAllMocks();
});

describe('navigation mirrored into browser history', () => {
  it('pushes one browser entry per navigation and replaces on a replace', () => {
    const navigation = open();
    const length = window.history.length;
    expect(browserIndex()).toBe(0);
    navigation.navigate({ thread: 'b' });
    navigation.navigate({ thread: 'c' });
    expect(window.history.length).toBe(length + 2);
    expect(browserIndex()).toBe(2);
    navigation.navigate({ thread: 'd' }, { replace: true });
    expect(window.history.length).toBe(length + 2);
    expect(browserIndex()).toBe(2);
  });

  it('moves through the browser history for the title-bar buttons and keys', async () => {
    const navigation = open();
    navigation.navigate({ thread: 'b' });
    navigation.navigate({ thread: 'c' });
    await traversed(() => navigation.go('back'));
    expect(thread(navigation)).toBe('b');
    expect(browserIndex()).toBe(1);
    await traversed(() => navigation.go('forward'));
    expect(thread(navigation)).toBe('c');
    expect(browserIndex()).toBe(2);
  });

  it('follows a browser traversal it did not start, as WebKit swipes and wry buttons do', async () => {
    const navigation = open();
    navigation.navigate({ thread: 'b' });
    navigation.navigate({ thread: 'c' });
    await traversed(() => window.history.back());
    expect(thread(navigation)).toBe('b');
    await traversed(() => window.history.go(-1));
    expect(thread(navigation)).toBe('a');
    expect(navigation.getState().back).toHaveLength(0);
    await traversed(() => window.history.go(2));
    expect(thread(navigation)).toBe('c');
    expect(navigation.getState().forward).toHaveLength(0);
  });

  it('stays aligned across a thread link, back, reload and forward', async () => {
    let navigation = open();
    navigation.navigate({ thread: 'linked', item: 'answer' });
    await traversed(() => navigation.go('back'));
    expect(thread(navigation)).toBe('a');
    navigation.save();
    navigation = open({ thread: 'ignored' });
    expect(thread(navigation)).toBe('a');
    expect(navigation.getState().forward).toHaveLength(1);
    expect(browserIndex()).toBe(0);
    await traversed(() => navigation.go('forward'));
    expect(navigation.getState().current.location).toEqual({ thread: 'linked', item: 'answer' });
    expect(browserIndex()).toBe(1);
  });

  it('drops stacks the browser cannot traverse when a fresh webview restores them', () => {
    const navigation = open();
    navigation.navigate({ thread: 'b' });
    navigation.navigate({ thread: 'c' });
    window.history.replaceState(null, '');
    const restored = open();
    expect(thread(restored)).toBe('c');
    expect(restored.getState().back).toHaveLength(0);
    expect(restored.getState().forward).toHaveLength(0);
    expect(browserIndex()).toBe(2);
  });

  it('keeps browser indices aligned after the back stack reaches its limit', async () => {
    const navigation = open({ thread: '0' });
    for (let index = 1; index <= NAVIGATION_LIMIT + 10; index++)
      navigation.navigate({ thread: String(index) });
    expect(navigation.getState().back).toHaveLength(NAVIGATION_LIMIT - 1);
    expect(browserIndex()).toBe(NAVIGATION_LIMIT + 10);
    await traversed(() => navigation.go('back'));
    expect(thread(navigation)).toBe(String(NAVIGATION_LIMIT + 9));
    expect(browserIndex()).toBe(NAVIGATION_LIMIT + 9);
  });

  it('stops following the browser once unbound', async () => {
    const navigation = open();
    navigation.navigate({ thread: 'b' });
    unbind?.();
    unbind = undefined;
    await traversed(() => window.history.back());
    expect(thread(navigation)).toBe('b');
  });

  it('keeps the saved views of entries a multi-entry traversal skips', async () => {
    let shown = 'a';
    const navigation = open({ thread: 'a' }, () => ({ documentTitle: shown }));
    navigation.navigate({ thread: 'b' });
    shown = 'b';
    navigation.navigate({ thread: 'c' });
    shown = 'c';
    await traversed(() => window.history.go(-2));
    expect(thread(navigation)).toBe('a');
    expect(navigation.getState().forward.map((entry) => entry.view?.documentTitle)).toEqual([
      'c',
      'b',
    ]);
  });

  it('drops entries the browser evicted from its back-forward list', async () => {
    const navigation = open({ thread: '0' });
    const native = Object.getOwnPropertyDescriptor(History.prototype, 'length')!.get!;
    vi.spyOn(window.history, 'length', 'get').mockImplementation(function (this: History) {
      return Math.min(native.call(this), 3);
    });
    for (let index = 1; index <= 5; index++) navigation.navigate({ thread: String(index) });
    expect(navigation.getState().back.map((entry) => entry.location.thread)).toEqual(['3', '4']);
    expect(browserIndex()).toBe(5);
    await traversed(() => navigation.go('back'));
    await traversed(() => navigation.go('back'));
    expect(thread(navigation)).toBe('3');
    expect(navigation.getState().back).toHaveLength(0);
  });

  it('skips extra joint-history entries inserted by a sub-frame in one back action', async () => {
    const navigation = open({ thread: 'a' });
    navigation.navigate({ thread: 'b' });
    // Simulate a preview iframe pushing two same-index entries (`location.hash = ...`).
    window.history.pushState({ riverPilot: 1 }, '');
    window.history.pushState({ riverPilot: 1 }, '');
    const done = new Promise<void>((resolve) => {
      const stop = navigation.subscribe(() => {
        if (thread(navigation) === 'a') {
          stop();
          resolve();
        }
      });
    });
    expect(navigation.go('back')).toBe(true);
    await done;
    expect(thread(navigation)).toBe('a');
    expect(browserIndex()).toBe(0);
  });

  it('keeps at most one browser.go() in flight while a traversal is slow and deduplicates frame notifications', async () => {
    const navigation = open({ thread: 'a' });
    navigation.navigate({ thread: 'b' });
    navigation.navigate({ thread: 'c' });
    const goSpy = vi.spyOn(window.history, 'go').mockImplementation(() => {});

    expect(navigation.go('back')).toBe(true);
    // Repeated go() or waiting while traversal has not settled must not issue extra hops.
    expect(navigation.go('back')).toBe(true);
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(goSpy).toHaveBeenCalledTimes(1);
    expect(goSpy).toHaveBeenCalledWith(-1);

    // Duplicate notifications for the same sub-frame position issue only one follow-up hop.
    navigation.onSubframeTraversal(-1, 'sess:1');
    navigation.onSubframeTraversal(-1, 'sess:1');
    expect(goSpy).toHaveBeenCalledTimes(2);
    // A distinct sub-frame position issues the next hop.
    navigation.onSubframeTraversal(-1, 'sess:0');
    expect(goSpy).toHaveBeenCalledTimes(3);
  });

  it('continues native-originated Back/Forward past sub-frame entries without a prior navigation.go()', () => {
    const navigation = open({ thread: 'a' });
    navigation.navigate({ thread: 'b' });
    const goSpy = vi.spyOn(window.history, 'go').mockImplementation(() => {});

    navigation.onSubframeTraversal(-1, 'sess:1');
    expect(goSpy).toHaveBeenCalledExactlyOnceWith(-1);
    // Duplicate for same position is ignored; next position continues.
    navigation.onSubframeTraversal(-1, 'sess:1');
    expect(goSpy).toHaveBeenCalledTimes(1);
    navigation.onSubframeTraversal(-1, 'sess:0');
    expect(goSpy).toHaveBeenCalledTimes(2);
  });
});
