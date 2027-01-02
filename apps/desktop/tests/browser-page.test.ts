// @vitest-environment jsdom
import { act, createElement, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { listen, type EventCallback } from '@tauri-apps/api/event';
import { afterEach, expect, it, vi } from 'vitest';
import { address, browserCall, BrowserPage, covered } from '../src/BrowserPage';
import { deliverFrameKey } from '../src/frameKeys';
import { send } from '../src/keys';
import { moving } from '../src/layoutMotion';
import { attachNavigationInputs, keyboardNavigationDirection } from '../src/navigationInputs';
import { defaultConfig } from '../src/types';
import { browserTab, emptyWorkspace, isDocumentTab, openTab } from '../src/workspace';

const host = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: host.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

it('reads what was typed as an address, a bare host, or a search', () => {
  expect(address('  https://example.com/a?b ')).toBe('https://example.com/a?b');
  expect(address('example.com')).toBe('https://example.com');
  expect(address('docs.example.com/guide')).toBe('https://docs.example.com/guide');
  expect(address('localhost:3000')).toBe('http://localhost:3000');
  expect(address('127.0.0.1:8080/health')).toBe('http://127.0.0.1:8080/health');
  expect(new URL(address('how do tides work')).searchParams.get('q')).toBe('how do tides work');
  expect(new URL(address('tides')).searchParams.get('q')).toBe('tides');
  expect(address('   ')).toBe('');
});

it('names a new browser tab so the host can label its page', () => {
  const first = browserTab();
  expect(first.id).toMatch(/^[A-Za-z0-9-]{1,64}$/);
  expect(first.id).not.toBe(browserTab().id);
  expect(first.url).toBe('');
  expect(isDocumentTab(first)).toBe(true);
});

it('keeps an open browser tab where its page is when an older copy of the tab is opened', () => {
  const blank = browserTab();
  const loaded = { ...blank, url: 'https://example.com/docs', title: 'Docs' };
  const state = openTab(openTab(emptyWorkspace, loaded), { id: 'work', kind: 'work' });
  // History going back to the tab holds the copy from when it was opened, with no address.
  const back = openTab(state, blank);
  expect(back.active).toBe(blank.id);
  expect(back.tabs.find((tab) => tab.id === blank.id)).toEqual(loaded);
});

it('numbers what it asks of the host, so the host can settle on the last ask', async () => {
  host.invoke.mockResolvedValue(undefined);
  await browserCall('browser_show', 'a', { url: 'https://example.com' });
  await browserCall('browser_hide', 'a');
  await browserCall('browser_close', 'b');
  const turns = host.invoke.mock.calls.map(([command, args]) => [command, args?.id, args?.turn]);
  expect(turns.map(([command, id]) => `${String(command)}:${String(id)}`)).toEqual([
    'browser_show:a',
    'browser_hide:a',
    'browser_close:b',
  ]);
  const numbers = turns.map(([, , number]) => number as number);
  expect(numbers[0]).toBeLessThan(numbers[1]);
  expect(numbers[1]).toBeLessThan(numbers[2]);
  expect(host.invoke.mock.calls[0][1]).toMatchObject({ url: 'https://example.com' });
});

it('gives a page way to what the window lays over it, but not to its own sheet', () => {
  const box = { left: 600, top: 40, right: 1000, bottom: 540 } as DOMRect;
  const over = (html: string) => {
    document.body.innerHTML = html;
    return covered(box);
  };
  expect(over('<div class="app"></div>')).toBe(false);
  // Dialogs are marked in more than one way; each covers the whole window.
  expect(over('<div role="dialog"></div>')).toBe(true);
  expect(over('<div class="modal-backdrop"><section class="modal"></section></div>')).toBe(true);
  // The thread list's sheet lies over the page; the workspace sheet is the pane the page is in.
  expect(over('<div class="app" data-sheet="threads"></div>')).toBe(true);
  expect(over('<div class="app" data-sheet="workspace"></div>')).toBe(false);
  // A dialog kept in the document while closed, as a popover is, covers nothing.
  over('<div role="dialog" popover></div>');
  document.querySelector('[role="dialog"]')!.checkVisibility = () => false;
  expect(covered(box)).toBe(false);
  // An older webview cannot say what is on screen; a dialog inside something with no box is not.
  expect(over('<div style="display: none"><div role="dialog"></div></div>')).toBe(false);
  expect(over('<div><div role="dialog"></div></div>')).toBe(true);
  document.body.innerHTML = '';
});

async function flushMutationsAndFrame(runFrame: () => void) {
  await Promise.resolve();
  await Promise.resolve();
  runFrame();
}

function mountActiveBrowser() {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host.invoke.mockReset();
  host.invoke.mockResolvedValue(null);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const frames: FrameRequestCallback[] = [];
  const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
    frames.push(callback);
    return frames.length;
  });
  vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});
  const runFrame = () => {
    const pending = frames.splice(0, frames.length);
    for (const callback of pending) callback(performance.now());
  };

  const app = document.createElement('div');
  app.className = 'app';
  const messages = document.createElement('div');
  messages.className = 'messages';
  const pane = document.createElement('div');
  app.append(messages, pane);
  document.body.append(app);

  const root = createRoot(pane);
  const tab = { id: 'tab-1', kind: 'browser' as const, url: 'https://example.com', title: 'Ex' };
  const frameRect = {
    left: 600,
    top: 40,
    right: 1000,
    bottom: 540,
    width: 400,
    height: 500,
  } as DOMRect;
  const rectSpy = vi
    .spyOn(HTMLElement.prototype, 'getBoundingClientRect')
    .mockImplementation(function (this: HTMLElement) {
      if (this.classList.contains('browser-frame')) return frameRect;
      return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 } as DOMRect;
    });

  return { app, messages, pane, root, tab, frameRect, rafSpy, rectSpy, runFrame };
}

it('ignores chat/transcript DOM appends without running overlay queries or geometry reads', async () => {
  const { messages, root, tab, rafSpy, rectSpy, runFrame } = mountActiveBrowser();
  try {
    await act(async () =>
      root.render(
        createElement(BrowserPage, {
          tab,
          active: true,
          update: () => {},
          fail: () => {},
        }),
      ),
    );
    expect(host.invoke).toHaveBeenCalledWith(
      'browser_show',
      expect.objectContaining({ id: 'tab-1', url: 'https://example.com' }),
    );

    const querySpy = vi.spyOn(document, 'querySelectorAll');
    querySpy.mockClear();
    rectSpy.mockClear();
    rafSpy.mockClear();
    host.invoke.mockClear();

    for (let i = 0; i < 20; i++) {
      const article = document.createElement('article');
      article.className = 'message assistant';
      const p = document.createElement('p');
      p.textContent = `streamed chunk ${i}`;
      const li = document.createElement('li');
      li.className = 'task-list-item';
      li.setAttribute('data-state', 'in_progress');
      const details = document.createElement('details');
      details.setAttribute('open', '');
      article.append(p, li, details);
      messages.append(article);
      details.dispatchEvent(new Event('toggle'));
      await flushMutationsAndFrame(runFrame);
    }

    expect(querySpy).not.toHaveBeenCalled();
    expect(rectSpy).not.toHaveBeenCalled();
    expect(rafSpy).not.toHaveBeenCalled();
    expect(host.invoke).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
  }
});

it('still occludes and restores the browser frame on menu, modal, popover, and layout changes', async () => {
  const { app, root, tab, rectSpy, runFrame } = mountActiveBrowser();
  const overlapping = {
    left: 650,
    top: 80,
    right: 850,
    bottom: 260,
    width: 200,
    height: 180,
  } as DOMRect;
  const outside = { left: 10, top: 10, right: 120, bottom: 90, width: 110, height: 80 } as DOMRect;
  try {
    await act(async () =>
      root.render(
        createElement(BrowserPage, {
          tab,
          active: true,
          update: () => {},
          fail: () => {},
        }),
      ),
    );
    host.invoke.mockClear();

    // 1. Overlapping context menu opens, then closes.
    const menu = document.createElement('div');
    menu.className = 'context-menu';
    menu.setAttribute('role', 'menu');
    menu.getBoundingClientRect = () => overlapping;
    document.body.append(menu);
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    menu.remove();
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    // 2. CommandPalette-style portal wrapper holding a role="dialog" descendant opens, then closes.
    const paletteOverlay = document.createElement('div');
    paletteOverlay.className = 'commands-overlay';
    const dialog = document.createElement('section');
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    paletteOverlay.append(dialog);
    document.body.append(paletteOverlay);
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    paletteOverlay.remove();
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    // 3. Native <dialog> toggling `open` attribute.
    const nativeDialog = document.createElement('dialog');
    app.append(nativeDialog);
    await flushMutationsAndFrame(runFrame);
    nativeDialog.setAttribute('open', '');
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    nativeDialog.removeAttribute('open');
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    // 4. Document outline popover toggling `data-state="open"` / `"closed"`.
    const outline = document.createElement('nav');
    outline.className = 'document-outline-popover';
    outline.setAttribute('data-state', 'closed');
    outline.getBoundingClientRect = () => overlapping;
    document.body.append(outline);
    await flushMutationsAndFrame(runFrame);
    outline.setAttribute('data-state', 'open');
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    outline.setAttribute('data-state', 'closed');
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    // 5. Existing menu growing into the frame when child items are added.
    let menuRect = outside;
    const dynamicMenu = document.createElement('div');
    dynamicMenu.setAttribute('role', 'menu');
    dynamicMenu.getBoundingClientRect = () => menuRect;
    document.body.append(dynamicMenu);
    await flushMutationsAndFrame(runFrame);
    host.invoke.mockClear();

    menuRect = overlapping;
    dynamicMenu.append(document.createElement('button'));
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    dynamicMenu.remove();
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    // 6. Popover `toggle` event on `.link-hover-bar`.
    let hoverVisible = false;
    const hoverBar = document.createElement('div');
    hoverBar.className = 'link-hover-bar';
    hoverBar.setAttribute('popover', 'manual');
    hoverBar.checkVisibility = () => hoverVisible;
    hoverBar.getBoundingClientRect = () => overlapping;
    document.body.append(hoverBar);
    await flushMutationsAndFrame(runFrame);
    host.invoke.mockClear();

    hoverVisible = true;
    hoverBar.dispatchEvent(new Event('toggle'));
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    hoverVisible = false;
    hoverBar.dispatchEvent(new Event('toggle'));
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    // 7. Layout attribute change on `.app` (`data-sheet="threads"`).
    app.setAttribute('data-sheet', 'threads');
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_hide');

    app.removeAttribute('data-sheet');
    await flushMutationsAndFrame(runFrame);
    expect(host.invoke.mock.calls.at(-1)?.[0]).toBe('browser_show');

    expect(rectSpy).toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
  }
});

it('keeps the page off screen while its pane slides in, then lays it over its frame', async () => {
  const { app, pane, root, tab, frameRect, runFrame } = mountActiveBrowser();
  vi.stubGlobal('matchMedia', () => ({ matches: false }));
  let now = 1000;
  vi.spyOn(performance, 'now').mockImplementation(() => now);
  Object.defineProperty(app, 'clientWidth', { value: 1400 });
  pane.className = 'document-pane';
  // The slide's own rule stands over the window's columns while it runs (`layoutMotion.ts`).
  let open = false;
  const columns = () => {
    const rule = [...document.head.querySelectorAll('style')]
      .map((style) => /grid-template-columns: ([^!]+)/.exec(style.textContent ?? '')?.[1])
      .find(Boolean);
    return rule?.trim() ?? (open ? '260px 1px 718px 1px 420px' : '260px 1px 1139px 0px 0px');
  };
  const paneLeft = () =>
    columns()
      .split(' ')
      .slice(0, 4)
      .reduce((left, width) => left + parseFloat(width), 0);
  const realStyle = window.getComputedStyle.bind(window);
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element) =>
    element === app
      ? ({ gridTemplateColumns: columns() } as CSSStyleDeclaration)
      : realStyle(element),
  );
  app.getBoundingClientRect = () => ({ left: 0, width: 1400 }) as DOMRect;
  pane.getBoundingClientRect = () =>
    (open ? { left: paneLeft(), width: 420 } : { left: 0, width: 0 }) as DOMRect;
  vi.mocked(HTMLElement.prototype.getBoundingClientRect).mockImplementation(function (
    this: HTMLElement,
  ) {
    if (!this.classList.contains('browser-frame')) return new DOMRect();
    return { ...frameRect, left: paneLeft(), right: paneLeft() + 420, width: 420 };
  });

  let show!: (active: boolean) => void;
  const Pane = () => {
    const [active, setActive] = useState(false);
    show = setActive;
    return createElement(BrowserPage, { tab, active, update: () => {}, fail: () => {} });
  };
  try {
    await act(async () => root.render(createElement(Pane)));
    host.invoke.mockClear();
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', false);
    const asks = () =>
      host.invoke.mock.calls.map(([command, args]) =>
        command === 'browser_show' ? (args?.frame as { x: number }).x : command,
      );

    moving(() => {
      open = true;
      app.dataset.right = 'shown';
      show(true);
    });
    expect(pane.dataset.sliding).toBe('');
    for (let elapsed = 0; elapsed < 260; elapsed += 20) {
      await flushMutationsAndFrame(runFrame);
      expect(asks()).toEqual(['browser_hide']);
      now += 20;
    }
    await flushMutationsAndFrame(runFrame);
    expect(pane.dataset.sliding).toBeUndefined();
    await flushMutationsAndFrame(runFrame);
    expect(asks()).toEqual(['browser_hide', 980]);
  } finally {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    await act(async () => root.unmount());
  }
});

it('gives Back to the page first, and to the window once the page has none', async () => {
  const { pane, root, tab } = mountActiveBrowser();
  const go = vi.fn(() => true);
  const detach = attachNavigationInputs(window, go, defaultConfig);
  let went = true;
  host.invoke.mockImplementation((command) =>
    Promise.resolve(
      command === 'browser_step'
        ? went
        : command === 'browser_show'
          ? { url: tab.url, steps: { back: true, forward: false } }
          : null,
    ),
  );
  // As the host hears it from the page's own window, once the pane has the tab on screen.
  pane.className = 'workspace-panel';
  const back = () =>
    act(async () => {
      deliverFrameKey(
        {
          key: '[',
          code: '',
          metaKey: false,
          ctrlKey: true,
          shiftKey: false,
          altKey: false,
          repeat: false,
          fromBrowser: true,
        },
        (event) => keyboardNavigationDirection(event, defaultConfig) !== undefined,
      );
    });
  try {
    await act(async () =>
      root.render(
        createElement(BrowserPage, { tab, active: true, update: () => {}, fail: () => {} }),
      ),
    );
    const bar = (name: string) =>
      pane.querySelector<HTMLButtonElement>(`.browser-bar [aria-label="${name}"]`)!;
    expect([bar('Back').disabled, bar('Forward').disabled]).toEqual([false, true]);

    await back();
    expect(host.invoke).toHaveBeenLastCalledWith(
      'browser_step',
      expect.objectContaining({ id: 'tab-1', steps: -1 }),
    );
    expect(go).not.toHaveBeenCalled();

    // The address bar gives way to the page's own address.
    const address = pane.querySelector<HTMLInputElement>('[aria-label="Address"]')!;
    address.focus();
    await back();
    expect(document.activeElement).not.toBe(address);

    went = false;
    await back();
    expect(go).toHaveBeenCalledExactlyOnceWith('back');

    // From the address bar on, key after key is the page's while it has a place to go to: each
    // is pressed where the focus really is.
    went = true;
    go.mockClear();
    const press = () =>
      act(async () => {
        document.activeElement!.dispatchEvent(
          new KeyboardEvent('keydown', {
            key: '[',
            ctrlKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
      });
    const steps = () => host.invoke.mock.calls.filter(([command]) => command === 'browser_step');
    for (const leave of [
      press,
      () => act(async () => pane.querySelector<HTMLFormElement>('.browser-bar')!.requestSubmit()),
    ]) {
      address.focus();
      await leave();
      expect(document.activeElement).not.toBe(address);
      host.invoke.mockClear();
      await press();
      await press();
      expect(steps()).toHaveLength(2);
    }
    expect(go).not.toHaveBeenCalled();

    // The menu's Back is the window's, wherever the cursor is.
    host.invoke.mockClear();
    address.focus();
    await act(async () => void send('navigate_back'));
    expect(host.invoke).not.toHaveBeenCalledWith('browser_step', expect.anything());
    expect(go).toHaveBeenCalledOnce();
  } finally {
    detach();
    await act(async () => root.unmount());
  }
});

it('keeps what the page says of its steps over an answer that comes late', async () => {
  const { app, pane, root, tab, runFrame } = mountActiveBrowser();
  const answers: ((seen: unknown) => void)[] = [];
  host.invoke.mockImplementation((command) =>
    command === 'browser_show'
      ? new Promise((resolve) => answers.push(resolve))
      : Promise.resolve(null),
  );
  vi.mocked(listen).mockClear();
  const at = (back: boolean, forward: boolean) => ({ url: tab.url, steps: { back, forward } });
  /** A dialog over the page comes and goes, so the window asks for the page again. */
  const reopen = async () => {
    const dialog = document.createElement('dialog');
    dialog.setAttribute('open', '');
    app.append(dialog);
    await flushMutationsAndFrame(runFrame);
    dialog.remove();
    await flushMutationsAndFrame(runFrame);
  };
  const disabled = () =>
    ['Back', 'Forward'].map(
      (name) =>
        pane.querySelector<HTMLButtonElement>(`.browser-bar [aria-label="${name}"]`)!.disabled,
    );
  try {
    await act(async () =>
      root.render(
        createElement(BrowserPage, { tab, active: true, update: () => {}, fail: () => {} }),
      ),
    );
    // A page still without an address says nothing of its steps; the next answer does.
    await act(async () => answers.shift()!(null));
    expect(disabled()).toEqual([false, false]);
    await reopen();
    await act(async () => answers.shift()!(at(true, false)));
    expect(disabled()).toEqual([false, true]);

    await reopen();
    expect(answers).toHaveLength(1);

    const says = vi.mocked(listen).mock.calls[0][1] as EventCallback<unknown>;
    await act(async () =>
      says({
        event: 'river-pilot-browser-page',
        id: 1,
        payload: { id: tab.id, steps: { back: false, forward: true } },
      }),
    );
    expect(disabled()).toEqual([true, false]);
    await act(async () => answers.shift()!(at(true, false)));
    expect(disabled()).toEqual([true, false]);
  } finally {
    await act(async () => root.unmount());
  }
});
