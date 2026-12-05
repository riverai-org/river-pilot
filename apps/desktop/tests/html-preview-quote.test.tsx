// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { backend } from '../src/api';
import { Daily } from '../src/Daily';
import type { EditorCommands } from '../src/editorCommands';
import FileEditor from '../src/FileEditor';
import { deliverFrameKey, type FrameKey } from '../src/frameKeys';
import { HtmlPreview } from '../src/HtmlPreview';
import { KeyConfig } from '../src/keys';
import { deliverPagePreview } from '../src/pagePreview';
import { useQuoteRequests, type QuoteTarget } from '../src/QuoteSelection';
import { defaultConfig, type Config, type DailyDay, type DailyPageView } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('../src/api', () => ({ act: vi.fn(async () => undefined), backend: vi.fn() }));

const open: QuoteTarget = { threadId: 'shown', locked: false };

// What the host tells the window of Ctrl+E, the default chord off a Mac.
const CTRL_E: FrameKey = {
  key: 'e',
  code: 'KeyE',
  metaKey: false,
  ctrlKey: true,
  shiftKey: false,
  altKey: false,
  repeat: false,
};

const report = `<!doctype html><html><head><style>p { color: rgb(1, 2, 3); }</style></head><body>
<h1 id="title" class="big">Release <em>notes</em></h1>
<p id="first">Ship the <b>fix</b> <a href="https://example.com/fix">today</a>.</p>
<ul><li>Retry in the loop</li><li id="last">Drop the <code>cache</code></li></ul>
<p id="other">Untouched paragraph</p>
</body></html>`;

let container: HTMLDivElement;
let root: Root;
let nextSession = 1;

function mockPreviewInvoke(extra?: (command: string, args?: unknown) => Promise<unknown>) {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const session = `quote-sess-${nextSession++}`;
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html` };
    }
    if (command === 'page_preview_close') return undefined;
    if (extra) return extra(command, args);
    return undefined;
  });
}

function sessionOf(frame: HTMLIFrameElement): string {
  const match = /^river-pilot-page:\/\/([^/]+)\//.exec(frame.getAttribute('src') ?? '');
  if (!match) throw new Error(`No river-pilot-page session in ${frame.getAttribute('src')}`);
  return match[1];
}

beforeEach(() => {
  nextSession = 1;
  mockPreviewInvoke();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  Range.prototype.getBoundingClientRect = () => new DOMRect();
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function MessageBox({ threadId, quote }: { threadId: string; quote(text: string): void }) {
  useQuoteRequests(threadId, quote);
  return null;
}

function select(frame: HTMLIFrameElement, text: string) {
  act(() => {
    deliverPagePreview({ kind: 'selection', session: sessionOf(frame), text });
  });
}

function press(key: FrameKey = CTRL_E) {
  let taken = false;
  act(() => {
    taken = deliverFrameKey(key);
  });
  return taken;
}

async function renderPreviews(
  quote: (text: string) => void,
  {
    target = open,
    config = defaultConfig,
    pages = [report],
  }: { target?: QuoteTarget; config?: Config; pages?: string[] } = {},
) {
  await act(async () => {
    root.render(
      <KeyConfig value={config}>
        <MessageBox threadId="shown" quote={quote} />
        {pages.map((html, index) => (
          <HtmlPreview
            key={index}
            html={html}
            name="report.html"
            host={null}
            quoteTarget={target}
          />
        ))}
      </KeyConfig>,
    );
  });
  return [...container.querySelectorAll('iframe')];
}

it('quotes the selected preview text and asks the isolated world to clear it when the shortcut is pressed', async () => {
  const quote = vi.fn();
  const [frame] = await renderPreviews(quote);
  const posted = vi.spyOn(frame.contentWindow!, 'postMessage');
  const shown = 'Ship the fix today.\n\nRetry in the loop\nDrop the';
  select(frame, shown);
  frame.focus();
  expect(document.activeElement).toBe(frame);

  expect(press()).toBe(true);
  expect(quote).toHaveBeenCalledExactlyOnceWith(shown);
  expect(posted).toHaveBeenCalledWith({ type: 'river-pilot.clearSelection' }, '*');
  expect(frame.getAttribute('sandbox')).toBe('allow-scripts');

  // Pressing again with cleared selection quotes nothing.
  press();
  expect(quote).toHaveBeenCalledTimes(1);
});

it('quotes nothing with nothing selected, blank space selected, or another key', async () => {
  const quote = vi.fn();
  const [frame] = await renderPreviews(quote);
  frame.focus();
  expect(press(), 'the frame hears the key').toBe(true);
  select(frame, '   ');
  press();
  select(frame, 'Ship the fix today');
  press({ ...CTRL_E, key: 'r' });
  press({ ...CTRL_E, shiftKey: true });
  expect(quote).not.toHaveBeenCalled();
});

it('leaves a key pressed outside every preview frame to the window, which heard it itself', async () => {
  const quote = vi.fn();
  const [frame] = await renderPreviews(quote);
  select(frame, 'Ship the fix today');
  const input = document.createElement('textarea');
  document.body.append(input);
  input.focus();
  expect(press()).toBe(false);
  expect(quote).not.toHaveBeenCalled();
});

it('quotes only from the frame the keyboard is in', async () => {
  const quote = vi.fn();
  const [first, second] = await renderPreviews(quote, {
    pages: [report, report.replace('Untouched paragraph', 'Second page')],
  });
  select(first, 'Ship the fix today');
  select(second, 'Second page');
  second.focus();
  press();
  expect(quote).toHaveBeenCalledExactlyOnceWith('Second page');
  first.focus();
  press();
  expect(quote).toHaveBeenLastCalledWith('Ship the fix today');
});

it('quotes nothing while the message box takes no edits, or with no chat to quote in', async () => {
  const quote = vi.fn();
  let [frame] = await renderPreviews(quote, { target: { ...open, locked: true } });
  select(frame, 'Ship the fix today');
  frame.focus();
  press();
  expect(quote).not.toHaveBeenCalled();
  await act(async () => {
    root.render(
      <KeyConfig value={defaultConfig}>
        <MessageBox threadId="shown" quote={quote} />
        <HtmlPreview html={report} name="report.html" host={null} />
      </KeyConfig>,
    );
  });
  [frame] = [...container.querySelectorAll('iframe')];
  select(frame, 'Ship the fix today');
  frame.focus();
  press();
  expect(quote).not.toHaveBeenCalled();
});

it('takes the chord keybindings.toml binds to quote_selection', async () => {
  const quote = vi.fn();
  const config: Config = {
    ...defaultConfig,
    keybindings: { chords: { quote_selection: ['alt+q'] }, bindings: {}, errors: [] },
  };
  const [frame] = await renderPreviews(quote, { config });
  select(frame, 'Ship the fix today');
  frame.focus();
  press();
  expect(quote).not.toHaveBeenCalled();
  press({ ...CTRL_E, ctrlKey: false, altKey: true, key: 'q', code: 'KeyQ' });
  expect(quote).toHaveBeenCalledExactlyOnceWith('Ship the fix today');
});

it('matches an Alt chord by the key’s place, as the window matches a key it hears', async () => {
  const quote = vi.fn();
  const config: Config = {
    ...defaultConfig,
    keybindings: { chords: { quote_selection: ['alt+a'] }, bindings: {}, errors: [] },
  };
  const [frame] = await renderPreviews(quote, { config });
  select(frame, 'Ship the fix today');
  frame.focus();
  press({ ...CTRL_E, ctrlKey: false, altKey: true, key: 'a', code: 'KeyQ' });
  expect(quote).not.toHaveBeenCalled();
  press({ ...CTRL_E, ctrlKey: false, altKey: true, key: 'q', code: 'KeyA' });
  expect(quote).toHaveBeenCalledExactlyOnceWith('Ship the fix today');
});

it("quotes from an HTML file's preview in the workspace pane", async () => {
  mockPreviewInvoke(async (command) => {
    if (command === 'watch_document') return { path: 'report.html', content: report, hash: 'h1' };
  });
  const quote = vi.fn();
  await act(async () => {
    root.render(
      <>
        <MessageBox threadId="shown" quote={quote} />
        <FileEditor
          path="report.html"
          cwd="/repo"
          host={null}
          active
          dirtyChanged={() => {}}
          commands={createRef<EditorCommands>()}
          renamed={() => {}}
          viewActions={null}
          openDocument={() => {}}
          quoteTarget={open}
        />
      </>,
    );
  });
  const frame = container.querySelector<HTMLIFrameElement>('.html-file-preview iframe')!;
  select(frame, 'Retry in the loop\nDrop the cache');
  frame.focus();
  press();
  expect(quote).toHaveBeenCalledExactlyOnceWith('Retry in the loop\nDrop the cache');
});

it("quotes from an HTML file's preview on Daily", async () => {
  const day: DailyDay = {
    date: '2026-10-16',
    today: '2026-10-16',
    blocks: [],
    pages: [],
    unread: 0,
    unreadDates: [],
  };
  const page: DailyPageView = {
    page: {
      id: 'p1',
      title: 'Release',
      body: '',
      block: 'b1',
      date: '2026-10-16',
      author: 'user',
      results: [],
      createdAt: '2026-10-16T00:00:00Z',
      updatedAt: '2026-10-16T00:00:00Z',
      revision: 1,
    },
    files: [
      {
        id: 'f1',
        name: 'report.html',
        kind: 'html',
        size: report.length,
        author: 'user',
        at: '2026-10-16T00:00:00Z',
        pages: ['p1'],
      },
    ],
  };
  vi.mocked(backend).mockImplementation(async (command, args) => {
    if (command === 'daily_file_text') return report;
    if (command === 'daily') return (args as { page?: string }).page ? page : day;
    return [];
  });
  const quote = vi.fn();
  await act(async () => {
    root.render(
      <>
        <MessageBox threadId="shown" quote={quote} />
        <Daily
          threads={[]}
          warps={[]}
          focus={{ date: '2026-10-16', page: 'p1' }}
          filesOf={() => ({ host: null, openDocument: () => {} })}
          select={() => {}}
          fail={(error) => {
            throw error;
          }}
          quoteTarget={open}
        />
      </>,
    );
  });
  const name = [...container.querySelectorAll('button')].find(
    (button) => button.textContent === 'report.html',
  )!;
  await act(async () => name.click());
  const frame = container.querySelector<HTMLIFrameElement>('.daily-file-preview iframe')!;
  select(frame, 'Untouched paragraph');
  frame.focus();
  press();
  expect(quote).toHaveBeenCalledExactlyOnceWith('Untouched paragraph');
});
