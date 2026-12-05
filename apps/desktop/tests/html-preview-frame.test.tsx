// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { FileThread, OpenThread } from '../src/hooks';
import { deliverPagePreview } from '../src/pagePreview';
import { clearDebugErrors, debugErrors } from '../src/report';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
const { HtmlPreview } = await import('../src/HtmlPreview');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let nextSession = 1;
const opened: { html: string; cwd: string | null; host: string | null; session: string }[] = [];
const closed: string[] = [];

beforeEach(() => {
  nextSession = 1;
  opened.length = 0;
  closed.length = 0;
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const { html, cwd, host } = args as { html: string; cwd: string | null; host: string | null };
      const session = `sess-${nextSession++}`;
      opened.push({ html, cwd, host, session });
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html` };
    }
    if (command === 'page_preview_close') {
      closed.push((args as { session: string }).session);
      return undefined;
    }
    return { sent: true };
  });
});

afterEach(() => {
  vi.mocked(openUrl).mockClear();
  vi.mocked(invoke).mockClear();
  clearDebugErrors();
});

it('serves each changed page in a fresh opaque-origin river-pilot-page frame and closes prior sessions', async () => {
  const container = document.createElement('div');
  const root = createRoot(container);
  const render = async (html: string) => {
    await act(async () => {
      root.render(<HtmlPreview html={html} name="report.html" dir="/ws" host={null} />);
    });
  };
  await render('<p>first</p>');
  const first = container.querySelector('iframe')!;
  expect(first.getAttribute('sandbox')).toBe('allow-scripts');
  expect(first.getAttribute('src')).toBe('river-pilot-page://sess-1/__riverPilot_index__.html');
  expect(first.hasAttribute('srcdoc')).toBe(false);
  expect(opened[0]).toEqual({ html: '<p>first</p>', cwd: '/ws', host: null, session: 'sess-1' });

  await render('<p>second</p>');
  const second = container.querySelector('iframe')!;
  expect(second).not.toBe(first);
  expect(second.getAttribute('sandbox')).toBe('allow-scripts');
  expect(second.getAttribute('src')).toBe('river-pilot-page://sess-2/__riverPilot_index__.html');
  expect(closed).toEqual(['sess-1']);

  await render('<p>second</p>');
  expect(container.querySelector('iframe'), 'an unchanged page keeps its frame').toBe(second);
  expect(opened).toHaveLength(2);

  await act(async () => root.unmount());
  expect(closed).toEqual(['sess-1', 'sess-2']);
});

async function preview({
  openThread = vi.fn(),
  openDocument,
  html = '<p><a href="https://github.com/river-pilot/repo/pull/7">PR 7</a></p>',
  threadId,
}: {
  openThread?: (id: string) => void;
  openDocument?: (path: string) => void;
  html?: string;
  threadId?: string;
} = {}) {
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () => {
    root.render(
      <OpenThread.Provider value={openThread}>
        <FileThread value={threadId}>
          <HtmlPreview html={html} name="dashboard.html" host={null} openDocument={openDocument} />
        </FileThread>
      </OpenThread.Provider>,
    );
  });
  const session = opened[opened.length - 1].session;
  return {
    session,
    frame: container.querySelector('iframe')!,
    unmount: async () => {
      await act(async () => root.unmount());
      container.remove();
    },
  };
}

it('opens allowed web, thread, and file links from isolated preview events and ignores disallowed schemes', async () => {
  const openThread = vi.fn();
  const openDocument = vi.fn();
  const view = await preview({ openThread, openDocument });

  await act(async () => {
    deliverPagePreview({
      kind: 'link',
      session: view.session,
      href: 'https://github.com/river-pilot/repo/pull/7',
    });
    deliverPagePreview({ kind: 'link', session: view.session, href: 'thread:a1b2-c3' });
    deliverPagePreview({ kind: 'link', session: view.session, href: 'notes/plan.md' });
    deliverPagePreview({ kind: 'link', session: view.session, href: 'javascript:alert(1)' });
    deliverPagePreview({ kind: 'link', session: view.session, href: 'data:text/html,hi' });
  });

  expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://github.com/river-pilot/repo/pull/7');
  expect(openThread).toHaveBeenCalledExactlyOnceWith('a1b2-c3');
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('notes/plan.md');
  await view.unmount();
});

it('ignores thread and file links when the surface provides no opener for them', async () => {
  const view = await preview({ openThread: undefined, openDocument: undefined });
  await act(async () => {
    deliverPagePreview({ kind: 'link', session: view.session, href: 'https://example.com' });
    deliverPagePreview({ kind: 'link', session: view.session, href: 'thread:a1b2-c3' });
    deliverPagePreview({ kind: 'link', session: view.session, href: 'notes/plan.md' });
  });
  expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://example.com/');
  await view.unmount();
});

it('logs a link that fails to open to the debug log when no thread owns the preview', async () => {
  vi.mocked(openUrl).mockRejectedValueOnce(new Error('No browser'));
  const view = await preview();
  await act(async () => {
    deliverPagePreview({
      kind: 'link',
      session: view.session,
      href: 'https://github.com/river-pilot/repo/pull/7',
    });
  });
  expect(debugErrors()).toEqual(['No browser']);
  await view.unmount();
});

it('reports a link that fails to open to the owning thread agent', async () => {
  vi.mocked(openUrl).mockRejectedValueOnce(new Error('No browser'));
  const view = await preview({ threadId: 'thread-html' });
  await act(async () => {
    deliverPagePreview({
      kind: 'link',
      session: view.session,
      href: 'https://github.com/river-pilot/repo/pull/7',
    });
  });
  expect(invoke).toHaveBeenCalledWith('act', {
    action: { action: 'report_error', id: 'thread-html', error: 'No browser' },
  });
  expect(debugErrors()).toEqual([]);
  await view.unmount();
});

it('closes a session that finishes opening after unmount', async () => {
  let resolveOpen!: (value: { session: string; url: string }) => void;
  vi.mocked(invoke).mockImplementation((command, args) => {
    if (command === 'page_preview_open') {
      return new Promise((resolve) => {
        resolveOpen = resolve;
      });
    }
    if (command === 'page_preview_close') {
      closed.push((args as { session: string }).session);
    }
    return Promise.resolve(undefined);
  });

  const container = document.createElement('div');
  const root = createRoot(container);
  act(() => {
    root.render(<HtmlPreview html="<p>late</p>" name="late.html" host={null} />);
  });
  act(() => root.unmount());
  await act(async () => {
    resolveOpen({ session: 'late-1', url: 'river-pilot-page://late-1/__riverPilot_index__.html' });
  });
  expect(closed).toEqual(['late-1']);
});
