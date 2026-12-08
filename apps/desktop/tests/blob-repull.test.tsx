// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { pathReference } from '../src/attachmentPreviews';
import { clearHeldImages } from '../src/imageReads';
import { ImagePreview } from '../src/ImagePreview';
import { useFileMatches } from '../src/useFileMatches';
import { clearWorkspaceFilesCache } from '../src/workspaceFiles';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const events = vi.hoisted(() => new Map<string, Set<(event: { payload: unknown }) => void>>());
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, listener: (event: { payload: unknown }) => void) => {
    const listeners = events.get(name) ?? new Set();
    events.set(name, listeners);
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
}));

const HOST = 'f80eac92';
const SHOT = '/home/ada/.local/share/river-pilot/attachments/3b8740f2/screenshot.png';
const PICTURE = `data:image/png;base64,${'A'.repeat(4096)}`;
const FILES = ['README.md', 'src/main.rs'];

/** Every call the host answered with a whole blob, by command. */
let sent: string[] = [];
/** Holds each `read_image` until it resolves, when set. */
let gate: Promise<void> | undefined;
/** Holds each `list_workspace_files` until it resolves, when set. */
let listGate: Promise<void> | undefined;

/** Answers each query with the listed paths that contain it. */
class SearchWorker {
  onmessage?: (event: { data: unknown }) => void;
  paths: string[] = [];
  postMessage(message: { paths?: string[]; query?: string }) {
    if (message.paths) this.paths = message.paths;
    const query = message.query;
    if (!query) return;
    const results = this.paths
      .filter((path) => path.includes(query))
      .map((path) => ({ path, score: 1, positions: [] }));
    queueMicrotask(() => this.onmessage?.({ data: { query, results } }));
  }
  terminate() {}
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('Worker', SearchWorker);
  sent = [];
  gate = undefined;
  listGate = undefined;
  clearHeldImages();
  clearWorkspaceFilesCache();
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const known = (args as { known?: string } | undefined)?.known;
    if (command === 'read_image') {
      await gate;
      if (known === 'shot-1') return { path: SHOT, etag: 'shot-1', unchanged: true };
      sent.push(command);
      return { path: SHOT, url: PICTURE, etag: 'shot-1' };
    }
    if (command === 'list_workspace_files') {
      await listGate;
      if (known === 'files-1') return { etag: 'files-1', unchanged: true };
      sent.push(command);
      return known === undefined ? FILES : { etag: 'files-1', paths: FILES };
    }
    return null;
  });
});

afterEach(() => {
  events.clear();
  document.body.innerHTML = '';
  vi.mocked(invoke).mockReset();
});

function reconnect() {
  for (const listener of events.get('river-pilot-peer-synced') ?? [])
    listener({ payload: { host: HOST } });
}

async function mount(node: React.ReactNode) {
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () => root.render(node));
  return { container, unmount: () => act(() => root.unmount()) };
}

const attachment = (
  <ImagePreview src={pathReference(SHOT)} alt="screenshot" host={HOST} variant="attachment" />
);

it('reads a remote picture once across remounts and reconnects, and shows it from the first frame', async () => {
  const first = await mount(attachment);
  expect(first.container.querySelector('img')?.getAttribute('src')).toBe(PICTURE);
  await first.unmount();

  for (let shown = 0; shown < 5; shown++) {
    let release!: () => void;
    gate = new Promise((done) => (release = done));
    const again = await mount(attachment);
    // Shown while its host is asked whether it changed: never a blank frame.
    expect(again.container.querySelector('img')?.getAttribute('src')).toBe(PICTURE);
    await act(async () => reconnect());
    await act(async () => release());
    expect(again.container.querySelector('img')?.getAttribute('src')).toBe(PICTURE);
    await again.unmount();
  }

  const reads = vi.mocked(invoke).mock.calls.filter(([command]) => command === 'read_image');
  expect(reads.length).toBe(6);
  expect(sent).toEqual(['read_image']);
});

it('shares one read between previews of the same picture shown at once', async () => {
  await mount(
    <>
      {attachment}
      {attachment}
    </>,
  );
  expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'read_image').length).toBe(
    1,
  );
});

function Palette({ query = '' }: { query?: string }) {
  const { paths, matches } = useFileMatches('/srv/repo', HOST, query);
  return (
    <>
      <output>{paths?.join(',')}</output>
      <ul>
        {matches?.results.map(({ path }) => (
          <li key={path}>{path}</li>
        ))}
      </ul>
    </>
  );
}

it('lists a remote workspace once across palette opens, showing the last list at once', async () => {
  const first = await mount(<Palette />);
  expect(first.container.textContent).toBe(FILES.join(','));
  await first.unmount();
  for (let opened = 0; opened < 5; opened++) {
    const again = await mount(<Palette />);
    expect(again.container.textContent).toBe(FILES.join(','));
    await again.unmount();
  }
  const lists = vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'list_workspace_files');
  expect(lists.length).toBe(6);
  expect(sent).toEqual(['list_workspace_files']);
});

it('searches the last list at once, and keeps its matches when the host says it is unchanged', async () => {
  await (await mount(<Palette />)).unmount();
  let release!: () => void;
  listGate = new Promise((done) => (release = done));
  const again = await mount(<Palette query="main" />);
  const shown = () => [...again.container.querySelectorAll('li')].map((item) => item.textContent);
  expect(shown()).toEqual(['src/main.rs']);
  await act(async () => release());
  expect(shown()).toEqual(['src/main.rs']);
  expect(sent).toEqual(['list_workspace_files']);
});
