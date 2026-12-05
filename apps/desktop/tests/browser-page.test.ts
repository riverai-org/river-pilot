// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { address, browserCall, covered } from '../src/BrowserPage';
import { browserTab, emptyWorkspace, isDocumentTab, openTab } from '../src/workspace';

const host = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: host.invoke }));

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
