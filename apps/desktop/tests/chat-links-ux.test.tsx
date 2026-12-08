// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl, revealItemInDir } from '@tauri-apps/plugin-opener';
import { workflow } from '../src/api';
import { copyText } from '../src/clipboard';
import {
  ChatMarkdown,
  DaemonCapabilities,
  FileThread,
  OpenRiverPilotLink,
  OpenBrowserTab,
  OpenThread,
  OpenWarp,
  ThreadDirectory,
  ThreadTitles,
} from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { covered } from '../src/BrowserPage';
import { CommandPalette } from '../src/CommandPalette';
import {
  clearRemoteFileUrlCache,
  openLinkRemoteForge,
  resolveRemoteFileUrl,
} from '../src/linkActions';
import { LinkHoverBar } from '../src/LinkHoverBar';
import { Markdown } from '../src/Markdown';
import { createNavigation, NavigationContext } from '../src/navigation';
import { PeerMessage } from '../src/PeerMessage';
import { groupPeers } from '../src/peerRows';
import { RecordPane } from '../src/RecordPane';
import { report } from '../src/report';
import { Toast } from '../src/Toast';
import type { Config, Item, Thread } from '../src/types';
import {
  emptyWorkspace,
  FILE_ALTERNATE_HOST,
  fileTab,
  getAlternateHost,
  OPEN_FILE_FINDER,
  OPEN_MACHINE_FILE,
  openTab,
  type FileAlternateHostUpdate,
  type FileFinderRequest,
  type MachineFileRequest,
} from '../src/workspace';
import { clearWorkspaceFilesCache, setWorkspaceFilesForTest } from '../src/workspaceFiles';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
  revealItemInDir: vi.fn().mockResolvedValue(undefined),
}));
vi.mock('../src/clipboard', () => ({ copyText: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report: vi.fn().mockResolvedValue(undefined),
}));
vi.mock('../src/api', () => ({
  workflow: vi.fn().mockResolvedValue({}),
  act: vi.fn().mockResolvedValue({}),
  isLinkError: () => false,
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Object.assign(HTMLElement.prototype, {
    showPopover(this: HTMLElement) {
      this.setAttribute('data-open', '');
    },
    hidePopover(this: HTMLElement) {
      this.removeAttribute('data-open');
    },
  });
  vi.useFakeTimers();
  clearRemoteFileUrlCache();
  clearWorkspaceFilesCache();
  setHostsForTest({
    self: { id: 'mac', name: 'Mac', os: 'macos', home: '/Users/ada' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-ada',
        state: 'connected',
        daemon: {
          os: 'linux',
          home: '/home/ada',
          capabilities: ['home_paths', 'file_remote_url'],
        },
      },
    ],
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => vi.runOnlyPendingTimers());
  await act(async () => root.unmount());
  container.remove();
  Reflect.deleteProperty(HTMLElement.prototype, 'showPopover');
  Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
  delete document.documentElement.dataset.mac;
  vi.clearAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('never renders a nested PathChip inside backticked link labels like [`mount.tsx#L63`](apps/desktop/src/mount.tsx#L63)', async () => {
  const openDocument = vi.fn();
  vi.mocked(invoke).mockResolvedValue({ path: '/repo/apps/desktop/src/mount.tsx', kind: 'file' });
  await act(async () =>
    root.render(
      <Markdown
        text="See [`mount.tsx#L63`](apps/desktop/src/mount.tsx#L63) for details."
        cwd="/repo"
        threadId="t-1"
        openDocument={openDocument}
      />,
    ),
  );
  const links = container.querySelectorAll<HTMLAnchorElement>('a.file-reference');
  expect(links).toHaveLength(1);
  expect(links[0].getAttribute('href')).toBe('apps/desktop/src/mount.tsx#L63');
  await act(async () => links[0].querySelector('code')!.click());
  expect(invoke).toHaveBeenCalledExactlyOnceWith('classify_path', {
    path: 'apps/desktop/src/mount.tsx',
    cwd: '/repo',
  });
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('apps/desktop/src/mount.tsx#L63');
  expect(report).not.toHaveBeenCalled();
});

it('shows minimal adaptive hover bar: Copy + Open in default browser on literal URLs, destination + actions on labeled links', async () => {
  await act(async () =>
    root.render(
      <>
        <Markdown
          text="Literal https://example.com/path and [Docs](https://docs.rs/tokio) and `src/main.rs` and [main](src/main.rs#L12)."
          cwd="/repo"
        />
        <LinkHoverBar />
      </>,
    ),
  );

  const hover = async (el: Element) => {
    await act(async () => {
      el.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    await act(async () => {
      vi.advanceTimersByTime(160);
    });
  };

  const webLinks = container.querySelectorAll<HTMLAnchorElement>('a.web-link');
  expect(webLinks).toHaveLength(2);

  // Literal URL: no redundant destination text, has Copy URL + Open in default browser.
  await hover(webLinks[0]);
  const bar = container.querySelector('.link-hover-bar')!;
  expect(bar.getAttribute('data-open')).toBe('');
  expect(bar.querySelector('.link-hover-dest')).toBeNull();
  expect(bar.querySelector('button[aria-label="Copy URL"]')).not.toBeNull();
  const extBtn = bar.querySelector<HTMLButtonElement>(
    'button[aria-label="Open in default browser"]',
  )!;
  expect(extBtn).not.toBeNull();
  await act(async () => extBtn.click());
  expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://example.com/path');

  // Labeled web link: shows domain/path destination + Copy + Open in default browser.
  await hover(webLinks[1]);
  expect(bar.querySelector('.link-hover-dest')?.textContent).toBe('docs.rs/tokio');
  const copyBtn = bar.querySelector<HTMLButtonElement>('button[aria-label="Copy URL"]')!;
  await act(async () => copyBtn.click());
  expect(copyText).toHaveBeenCalledWith('https://docs.rs/tokio');

  // Literal file chip vs labeled file chip.
  const fileChips = container.querySelectorAll<HTMLAnchorElement>('a.file-reference');
  await hover(fileChips[0]);
  expect(bar.querySelector('.link-hover-dest')).toBeNull();
  expect(bar.querySelector('button[aria-label="Open in default browser"]')).toBeNull();

  await hover(fileChips[1]);
  expect(bar.querySelector('.link-hover-dest')?.textContent).toBe('src/main.rs:12');
});

it('supports unified right-click menus and Alt+Click quick-copy on web and thread links', async () => {
  document.documentElement.dataset.mac = '';
  const openBrowserTab = vi.fn();
  const openRiverPilot = vi.fn();
  const openWarp = vi.fn();
  await act(async () =>
    root.render(
      <OpenBrowserTab value={openBrowserTab}>
        <OpenRiverPilotLink value={openRiverPilot}>
          <OpenWarp value={openWarp}>
            <ThreadTitles value={{ 't-peer': 'Worker' }}>
              <OpenThread value={vi.fn()}>
                <Markdown
                  text="[River Pilot](https://github.com/acme/pilot) [@Worker](thread:t-peer) [deep](river-pilot://thread/t-peer) [w](warp:w-1)"
                  cwd="/repo"
                />
                <Toast />
              </OpenThread>
            </ThreadTitles>
          </OpenWarp>
        </OpenRiverPilotLink>
      </OpenBrowserTab>,
    ),
  );

  const web = container.querySelector<HTMLAnchorElement>('a.web-link')!;
  // Left-click opens built-in browser tab on macOS.
  await act(async () => web.click());
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://github.com/acme/pilot');

  // Alt+Click copies URL instead of opening.
  await act(async () => {
    web.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, altKey: true }));
  });
  expect(copyText).toHaveBeenCalledWith('https://github.com/acme/pilot');
  expect(openBrowserTab).toHaveBeenCalledTimes(1);

  // Right-click web link shows Copy URL, Open in default browser, Open in River Pilot tab, Copy link text.
  await act(async () => {
    web.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }));
  });
  const webMenu = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].map(
    (b) => b.textContent,
  );
  expect(webMenu).toEqual([
    'Copy URL',
    'Open in default browser',
    'Open in River Pilot tab',
    'Copy link text',
  ]);

  // river-pilot:// and warp: links navigate in-app.
  const internals = container.querySelectorAll<HTMLAnchorElement>('a.internal-link');
  await act(async () => internals[0].click());
  await act(async () => internals[1].click());
  expect(openRiverPilot).toHaveBeenCalledExactlyOnceWith('river-pilot://thread/t-peer');
  expect(openWarp).toHaveBeenCalledExactlyOnceWith('w-1');

  // Thread chip right-click menu offers Copy reference & Copy river-pilot:// link.
  const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;
  await act(async () => {
    threadChip.dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }),
    );
  });
  const threadMenu = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].map(
    (b) => b.textContent,
  );
  expect(threadMenu).toEqual(['Open', 'Copy reference', 'Copy river-pilot:// link']);
});

it('shows anchored missing-file popover with Copy path, Find in workspace, and Reported to agent', async () => {
  const findRequests: FileFinderRequest[] = [];
  const onFind = (e: Event) => findRequests.push((e as CustomEvent<FileFinderRequest>).detail);
  window.addEventListener(OPEN_FILE_FINDER, onFind);
  try {
    vi.mocked(invoke).mockResolvedValue({ path: '/repo/src/missing.ts', kind: 'missing' });
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['home_paths', 'file_remote_url']}>
          <Markdown text="`src/missing.ts`" cwd="/repo" threadId="t-1" />
        </DaemonCapabilities>,
      ),
    );
    const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => chip.click());
    expect(chip.getAttribute('data-missing')).toBe('true');
    const pop = document.querySelector('.link-missing-popover')!;
    expect(pop).not.toBeNull();
    expect(pop.textContent).toContain('Not found on Mac');
    expect(pop.textContent).toContain('Reported to agent');
    expect(report).toHaveBeenCalledTimes(1);

    const findBtn = [...pop.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Find in workspace',
    )!;
    await act(async () => findBtn.click());
    expect(findRequests).toEqual([{ query: 'missing.ts', threadId: 't-1' }]);
  } finally {
    window.removeEventListener(OPEN_FILE_FINDER, onFind);
  }
});

it('resolves file links inside PeerMessage using the writer thread host and workspace', async () => {
  const machineFiles: MachineFileRequest[] = [];
  const onMachine = (e: Event) => machineFiles.push((e as CustomEvent<MachineFileRequest>).detail);
  window.addEventListener(OPEN_MACHINE_FILE, onMachine);
  try {
    vi.mocked(invoke).mockResolvedValue({
      path: '/home/ada/code/worker/src/lib.rs',
      kind: 'file',
    });
    const peerItem: Item = {
      id: 'p-1',
      threadId: 'mac-parent',
      kind: 'peer',
      state: 'complete',
      from: 'vm-worker',
      text: 'Updated [lib.rs](src/lib.rs#L9).',
    };
    const rows = groupPeers([peerItem]);
    const peerRow = rows[0].kind === 'peers' ? rows[0] : undefined;
    expect(peerRow).toBeDefined();

    await act(async () =>
      root.render(
        <ThreadDirectory
          value={[
            {
              id: 'vm-worker',
              title: 'VM Worker',
              placement: 'active',
              host: 'vm',
              cwd: '/home/ada/code/worker',
            },
          ]}
        >
          <ThreadTitles value={{ 'vm-worker': 'VM Worker' }}>
            <PeerMessage
              row={peerRow!}
              cwd="/Users/ada/mac-parent"
              openDocument={vi.fn()}
              fail={vi.fn()}
            />
          </ThreadTitles>
        </ThreadDirectory>,
      ),
    );
    const details = container.querySelector<HTMLDetailsElement>('details')!;
    await act(async () => {
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => chip.click());
    expect(invoke).toHaveBeenCalledWith('classify_path', {
      path: 'src/lib.rs',
      cwd: '/home/ada/code/worker',
      host: 'vm',
    });
    expect(machineFiles).toEqual([
      {
        path: '/home/ada/code/worker/src/lib.rs',
        host: 'vm',
        location: { line: 9, column: 1 },
        threadId: 'vm-worker',
      },
    ]);
  } finally {
    window.removeEventListener(OPEN_MACHINE_FILE, onMachine);
  }
});

it('preserves absolute Windows drive links inside PeerMessage without prepending writer cwd', async () => {
  const machineFiles: MachineFileRequest[] = [];
  const onMachine = (e: Event) => machineFiles.push((e as CustomEvent<MachineFileRequest>).detail);
  window.addEventListener(OPEN_MACHINE_FILE, onMachine);
  try {
    vi.mocked(invoke).mockResolvedValue({
      path: String.raw`C:\images\shot.png`,
      kind: 'file',
    });
    const peerItem: Item = {
      id: 'p-win-1',
      threadId: 'mac-parent',
      kind: 'peer',
      state: 'complete',
      from: 'win-worker',
      text: String.raw`Captured [shot](C:\images\shot.png).`,
    };
    const rows = groupPeers([peerItem]);
    const peerRow = rows[0].kind === 'peers' ? rows[0] : undefined;
    expect(peerRow).toBeDefined();

    await act(async () =>
      root.render(
        <ThreadDirectory
          value={[
            {
              id: 'win-worker',
              title: 'Win Worker',
              placement: 'active',
              host: 'win-host',
              cwd: String.raw`C:\repo`,
            },
          ]}
        >
          <ThreadTitles value={{ 'win-worker': 'Win Worker' }}>
            <PeerMessage
              row={peerRow!}
              cwd="/Users/ada/mac-parent"
              openDocument={vi.fn()}
              fail={vi.fn()}
            />
          </ThreadTitles>
        </ThreadDirectory>,
      ),
    );
    const details = container.querySelector<HTMLDetailsElement>('details')!;
    await act(async () => {
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => chip.click());
    expect(machineFiles).toEqual([
      {
        path: String.raw`C:\images\shot.png`,
        host: 'win-host',
        location: undefined,
        threadId: 'win-worker',
      },
    ]);
  } finally {
    window.removeEventListener(OPEN_MACHINE_FILE, onMachine);
  }
});

it('opens an available primary file immediately without waiting for a stalled alternate-host lookup', async () => {
  const openDocument = vi.fn();
  const updates: FileAlternateHostUpdate[] = [];
  const onUpdate = (e: Event) => updates.push((e as CustomEvent<FileAlternateHostUpdate>).detail);
  window.addEventListener(FILE_ALTERNATE_HOST, onUpdate);
  try {
    let releaseLocal!: (value: unknown) => void;
    vi.mocked(invoke).mockImplementation(async (_command, args) => {
      if ((args as { host?: string }).host === 'vm') {
        return { path: '/home/ada/.gitconfig', kind: 'file' };
      }
      return new Promise((resolve) => {
        releaseLocal = resolve;
      });
    });
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['home_paths']}>
          <Markdown
            text="`~/.gitconfig`"
            cwd="/home/ada/code"
            host="vm"
            threadId="t-vm"
            openDocument={openDocument}
          />
        </DaemonCapabilities>,
      ),
    );
    const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => chip.click());
    // Primary opened immediately while the local stat is still pending.
    expect(openDocument).toHaveBeenCalledExactlyOnceWith('~/.gitconfig');
    expect(chip.getAttribute('aria-busy')).toBe('false');
    expect(getAlternateHost('vm', '/home/ada/.gitconfig')).toBeUndefined();

    // Once the secondary lookup resolves, alternateHost updates live.
    await act(async () => releaseLocal({ path: '/Users/ada/.gitconfig', kind: 'file' }));
    expect(getAlternateHost('vm', '/home/ada/.gitconfig')).toEqual({
      host: null,
      path: '/Users/ada/.gitconfig',
    });
    expect(updates.at(-1)).toEqual({
      host: 'vm',
      path: '/home/ada/.gitconfig',
      alternateHost: { host: null, path: '/Users/ada/.gitconfig' },
    });
  } finally {
    window.removeEventListener(FILE_ALTERNATE_HOST, onUpdate);
  }
});

it('resolves bare filenames with :line anchors against the workspace basename index', async () => {
  const openDocument = vi.fn();
  setWorkspaceFilesForTest('/repo', null, ['apps/desktop/src/Markdown.tsx']);
  vi.mocked(invoke).mockResolvedValue({
    path: '/repo/apps/desktop/src/Markdown.tsx',
    kind: 'file',
  });
  await act(async () =>
    root.render(
      <Markdown text="Check `Markdown.tsx:42`." cwd="/repo" openDocument={openDocument} />,
    ),
  );
  const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
  expect(chip.getAttribute('href')).toBe('apps/desktop/src/Markdown.tsx:42');
  await act(async () => chip.click());
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('apps/desktop/src/Markdown.tsx:42');
});

it('does not poison remote forge lookups after a transient failure', async () => {
  vi.mocked(invoke).mockRejectedValueOnce(new Error('transient git error')).mockResolvedValueOnce({
    url: 'https://github.com/acme/pilot/blob/abc/src/main.rs',
    forge: 'GitHub',
  });
  const first = await resolveRemoteFileUrl('src/main.rs', '/repo', null, ['file_remote_url']);
  expect(first).toBeNull();
  const second = await resolveRemoteFileUrl(
    'src/main.rs',
    '/repo',
    null,
    ['file_remote_url'],
    'src/main.rs:12',
  );
  expect(second).toEqual({
    url: 'https://github.com/acme/pilot/blob/abc/src/main.rs#L12',
    forge: 'GitHub',
  });
});

it('reports hover-bar external-opener and clipboard failures to the owning thread', async () => {
  vi.mocked(openUrl).mockRejectedValueOnce(new Error('browser launch failed'));
  await act(async () =>
    root.render(
      <>
        <Markdown text="https://example.com/fail" cwd="/repo" threadId="t-err" />
        <LinkHoverBar />
      </>,
    ),
  );
  const link = container.querySelector<HTMLAnchorElement>('a.web-link')!;
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  });
  await act(async () => {
    vi.advanceTimersByTime(160);
  });
  const extBtn = container.querySelector<HTMLButtonElement>(
    '.link-hover-bar button[aria-label="Open in default browser"]',
  )!;
  await act(async () => extBtn.click());
  expect(report).toHaveBeenCalledWith(expect.any(Error), 't-err');
});

it('detects overlapping .pr-preview popovers in BrowserPage covered() while ignoring non-overlapping ones', () => {
  const preview = document.createElement('div');
  preview.className = 'thread-tooltip pr-preview';
  document.body.append(preview);
  try {
    const paneBox = {
      left: 400,
      top: 100,
      right: 900,
      bottom: 700,
      width: 500,
      height: 600,
    } as DOMRect;
    preview.getBoundingClientRect = () =>
      ({ left: 420, top: 120, right: 620, bottom: 220, width: 200, height: 100 }) as DOMRect;
    expect(covered(paneBox)).toBe(true);
    preview.getBoundingClientRect = () =>
      ({ left: 20, top: 120, right: 300, bottom: 220, width: 280, height: 100 }) as DOMRect;
    expect(covered(paneBox)).toBe(false);
  } finally {
    preview.remove();
  }
});

it('clears a previously recorded alternateHost when reopening a file tab without one', () => {
  const preview = {
    kind: 'text' as const,
    document: { path: '/home/ada/.gitconfig', content: '', hash: 'h' },
  };
  const withAlt = openTab(
    emptyWorkspace,
    fileTab(preview, '/home/ada', undefined, 'vm', { host: null, path: '/Users/ada/.gitconfig' }),
  );
  expect(withAlt.tabs[0].kind === 'file' && withAlt.tabs[0].alternateHost).toEqual({
    host: null,
    path: '/Users/ada/.gitconfig',
  });
  const cleared = openTab(withAlt, fileTab(preview, '/home/ada', undefined, 'vm', undefined));
  expect(cleared.tabs[0].kind === 'file' && cleared.tabs[0].alternateHost).toBeUndefined();
});

it('searches the peer writer checkout when CommandPalette opens with fileThread and opens matches on the peer host', async () => {
  const machineFiles: MachineFileRequest[] = [];
  const onMachine = (e: Event) => machineFiles.push((e as CustomEvent<MachineFileRequest>).detail);
  window.addEventListener(OPEN_MACHINE_FILE, onMachine);
  class FakeWorker {
    onmessage: ((event: { data: unknown }) => void) | null = null;
    onerror: ((event: unknown) => void) | null = null;
    private paths: string[] = [];
    postMessage(msg: { paths?: string[]; query?: string }) {
      if (msg.paths) this.paths = msg.paths;
      if (msg.query !== undefined) {
        const query = msg.query;
        this.onmessage?.({
          data: {
            query,
            results: this.paths
              .filter((p) => p.includes(query))
              .map((p) => ({ path: p, positions: [] })),
          },
        });
      }
    }
    terminate() {}
  }
  vi.stubGlobal('Worker', FakeWorker);
  Element.prototype.scrollIntoView = vi.fn();
  try {
    vi.mocked(invoke).mockResolvedValue(['src/lib.rs']);
    const macParent = {
      id: 'mac-parent',
      title: 'Parent',
      cwd: '/Users/ada/mac-parent',
      placement: 'active',
      status: 'idle',
    } as Thread;
    const vmWriter = {
      id: 'vm-worker',
      title: 'VM Worker',
      cwd: '/home/ada/code/worker',
      host: 'vm',
      placement: 'active',
      status: 'idle',
    } as Thread;
    const config = { keys: {}, keybindings: {} } as unknown as Config;

    await act(async () =>
      root.render(
        <CommandPalette
          config={config}
          threads={[macParent, vmWriter]}
          thread={macParent}
          fileThread={vmWriter}
          split={false}
          needs={0}
          select={vi.fn()}
          openSettings={vi.fn()}
          refreshThread={vi.fn()}
          refreshAll={vi.fn()}
          initialQuery="lib.rs"
          initialScope="files"
          close={vi.fn()}
        />,
      ),
    );
    expect(invoke).toHaveBeenCalledWith('list_workspace_files', {
      cwd: '/home/ada/code/worker',
      host: 'vm',
      known: '',
    });
    const option = document.querySelector<HTMLElement>('[role="option"]')!;
    expect(option).not.toBeNull();
    await act(async () => option.click());
    expect(machineFiles).toEqual([
      {
        path: '/home/ada/code/worker/src/lib.rs',
        host: 'vm',
        threadId: 'vm-worker',
      },
    ]);
  } finally {
    window.removeEventListener(OPEN_MACHINE_FILE, onMachine);
  }
});

it('attributes thread-chip Alt+Click, hover, and context-menu copy errors to the explicit Markdown writer thread', async () => {
  vi.mocked(copyText).mockRejectedValue(new Error('clipboard unavailable'));
  await act(async () =>
    root.render(
      <FileThread value="recipient-thread">
        <ThreadTitles value={{ 'target-1': 'Target' }}>
          <OpenThread value={vi.fn()}>
            <Markdown text="See [@Target](thread:target-1)" cwd="/repo" threadId="writer-thread" />
          </OpenThread>
        </ThreadTitles>
      </FileThread>,
    ),
  );
  const chip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;
  expect(chip.dataset.linkThread).toBe('writer-thread');

  await act(async () => {
    chip.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, altKey: true }));
  });
  expect(report).toHaveBeenCalledWith(expect.any(Error), 'writer-thread');

  vi.mocked(report).mockClear();
  await act(async () => {
    chip.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 5, clientY: 5 }));
  });
  const copyRef = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
    (b) => b.textContent === 'Copy reference',
  )!;
  await act(async () => copyRef.click());
  expect(report).toHaveBeenCalledWith(expect.any(Error), 'writer-thread');
});

it('reports external-browser fallback failures from openLinkRemoteForge to the owning thread', async () => {
  delete document.documentElement.dataset.mac;
  vi.mocked(openUrl).mockRejectedValueOnce(new Error('xdg-open failed'));
  openLinkRemoteForge('https://github.com/acme/pilot/blob/abc/src/main.rs', 't-forge', false);
  await act(async () => {});
  expect(report).toHaveBeenCalledWith(expect.any(Error), 't-forge');
});

it('amends navigation history for FILE_ALTERNATE_HOST without navigating away from unrelated destinations', async () => {
  const storage = new Map<string, string>();
  const store = {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => void storage.set(k, v),
  };
  const tab = fileTab(
    { kind: 'text', document: { path: '/home/ada/.gitconfig', content: '', hash: 'h' } },
    '/home/ada',
    undefined,
    'vm',
  );
  const history = createNavigation(
    { thread: 't-vm', destination: 'history', document: tab },
    store,
  );
  const navigateSpy = vi.spyOn(history, 'navigate');
  const thread = {
    id: 't-vm',
    title: 'VM thread',
    cwd: '/home/ada',
    host: 'vm',
    placement: 'active',
    status: 'idle',
  } as Thread;
  localStorage.setItem(
    'river-pilot-workspace-t-vm',
    JSON.stringify({ tabs: [tab], active: tab.id, document: '' }),
  );
  try {
    await act(async () =>
      root.render(
        <NavigationContext value={{ history, entry: history.getState().current }}>
          <RecordPane
            actionsTarget={null}
            dates={{ from: '2026-11-25', to: '2026-12-02' }}
            setDates={vi.fn()}
            save={vi.fn()}
            finish={vi.fn()}
            thread={thread}
            threads={[thread]}
            warps={[]}
            config={{ keys: {}, keybindings: {} } as unknown as Config}
            details={undefined}
            openPalette={vi.fn()}
            fail={vi.fn()}
            select={vi.fn()}
            visible
            reveal={vi.fn()}
          />
        </NavigationContext>,
      ),
    );

    // Unrelated FILE_ALTERNATE_HOST event leaves destination and history untouched.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(FILE_ALTERNATE_HOST, {
          detail: {
            host: 'vm',
            path: '/home/ada/unrelated.txt',
            alternateHost: { host: null, path: '/Users/ada/unrelated.txt' },
          } satisfies FileAlternateHostUpdate,
        }),
      );
    });
    expect(navigateSpy).not.toHaveBeenCalled();
    expect(history.getState().current.location.destination).toBe('history');

    // Matching FILE_ALTERNATE_HOST amends the current history document without calling navigate.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(FILE_ALTERNATE_HOST, {
          detail: {
            host: 'vm',
            path: '/home/ada/.gitconfig',
            alternateHost: { host: null, path: '/Users/ada/.gitconfig' },
          } satisfies FileAlternateHostUpdate,
        }),
      );
    });
    expect(navigateSpy).not.toHaveBeenCalled();
    const loc = history.getState().current.location;
    expect(loc.destination).toBe('history');
    expect(loc.document?.kind === 'file' && loc.document.alternateHost).toEqual({
      host: null,
      path: '/Users/ada/.gitconfig',
    });
  } finally {
    localStorage.removeItem('river-pilot-workspace-t-vm');
  }
});

it('omits redundant hover destination for www.* autolinks and case/slash-equivalent labels, positions snugly with side, and dismisses fast', async () => {
  await act(async () =>
    root.render(
      <>
        <Markdown
          text="Auto www.example.com/guide, equivalent [EXAMPLE.COM/Guide/](https://example.com/Guide), and [Docs](https://docs.rs/tokio)."
          cwd="/repo"
        />
        <LinkHoverBar />
      </>,
    ),
  );

  const webLinks = container.querySelectorAll<HTMLAnchorElement>('a.web-link');
  expect(webLinks).toHaveLength(3);
  expect(webLinks[0].dataset.linkDest).toBeUndefined();
  expect(webLinks[1].dataset.linkDest).toBeUndefined();
  expect(webLinks[2].dataset.linkDest).toBe('docs.rs/tokio');

  // Position link with room above so hover bar lands above with a snug 4px gap.
  webLinks[0].getBoundingClientRect = () =>
    ({ left: 100, top: 120, right: 240, bottom: 138, width: 140, height: 18 }) as DOMRect;
  const bar = container.querySelector<HTMLDivElement>('.link-hover-bar')!;
  bar.getBoundingClientRect = () =>
    ({ left: 0, top: 0, right: 60, bottom: 28, width: 60, height: 28 }) as DOMRect;

  await act(async () => {
    webLinks[0].dispatchEvent(new MouseEvent('mouseover', { bubbles: true, clientY: 129 }));
  });
  await act(async () => {
    vi.advanceTimersByTime(160);
  });
  expect(bar.getAttribute('data-open')).toBe('');
  expect(bar.dataset.side).toBe('above');
  expect(bar.style.top).toBe('88px'); // 120 - 28 - 4
  expect(bar.querySelector('.link-hover-dest')).toBeNull();

  // Moving into the bar/bridge keeps it open indefinitely (no premature hide).
  await act(async () => {
    bar.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    bar.dispatchEvent(new MouseEvent('mouseenter', { bubbles: false }));
  });
  await act(async () => {
    vi.advanceTimersByTime(500);
  });
  expect(bar.getAttribute('data-open')).toBe('');

  // Leaving the bar dismisses snappily (within 60 ms).
  await act(async () => {
    bar.dispatchEvent(new MouseEvent('mouseleave', { bubbles: false }));
    document.body.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  });
  await act(async () => {
    vi.advanceTimersByTime(60);
  });
  expect(bar.getAttribute('data-open')).toBeNull();

  // Near top of viewport, hover bar flips below and sets data-side="below".
  webLinks[2].getBoundingClientRect = () =>
    ({ left: 100, top: 10, right: 160, bottom: 28, width: 60, height: 18 }) as DOMRect;
  await act(async () => {
    webLinks[2].dispatchEvent(new MouseEvent('mouseover', { bubbles: true, clientY: 19 }));
  });
  await act(async () => {
    vi.advanceTimersByTime(160);
  });
  expect(bar.dataset.side).toBe('below');
  expect(bar.style.top).toBe('32px'); // 28 + 4
  expect(bar.querySelector('.link-hover-dest')?.textContent).toBe('docs.rs/tokio');

  // Leaving the link into non-link text dismisses quickly (within 70 ms).
  await act(async () => {
    document.body.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  });
  await act(async () => {
    vi.advanceTimersByTime(70);
  });
  expect(bar.getAttribute('data-open')).toBeNull();
});

it('tracks wrapped multi-line link fragments on re-entry and pointer movement without overlapping bridge height', async () => {
  await act(async () =>
    root.render(
      <>
        <Markdown text="[Long wrapped link](https://docs.rs/tokio)" cwd="/repo" />
        <LinkHoverBar />
      </>,
    ),
  );

  const link = container.querySelector<HTMLAnchorElement>('a.web-link')!;
  const line1 = { left: 200, top: 120, right: 320, bottom: 138, width: 120, height: 18 } as DOMRect;
  const line2 = { left: 40, top: 144, right: 160, bottom: 162, width: 120, height: 18 } as DOMRect;
  link.getClientRects = () =>
    Object.assign([line1, line2], {
      item: (i: number) => [line1, line2][i] ?? null,
    }) as DOMRectList;

  const bar = container.querySelector<HTMLDivElement>('.link-hover-bar')!;
  bar.getBoundingClientRect = () => {
    const top = parseFloat(bar.style.top) || 0;
    const left = parseFloat(bar.style.left) || 0;
    return { left, top, right: left + 80, bottom: top + 28, width: 80, height: 28 } as DOMRect;
  };

  // Hover first wrapped line (y=129) → bar sits above line1 (120 - 28 - 4 = 88px), bridge=4px.
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mouseover', { bubbles: true, clientY: 129 }));
  });
  await act(async () => {
    vi.advanceTimersByTime(160);
  });
  expect(bar.style.top).toBe('88px');
  expect(bar.style.getPropertyValue('--link-hover-bridge')).toBe('4px');

  // Move pointer directly onto second wrapped line (y=153) → bar follows line2 (144 - 28 - 4 = 112px).
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mousemove', { bubbles: true, clientY: 153 }));
  });
  expect(bar.style.top).toBe('112px');

  // Leave briefly, then re-enter line1 during warm window → bar snaps back to line1 (88px).
  await act(async () => {
    document.body.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  });
  await act(async () => {
    vi.advanceTimersByTime(20);
  });
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mouseover', { bubbles: true, clientY: 129 }));
  });
  expect(bar.style.top).toBe('88px');
});

it('requires an explicit choice before substituting another peer host when the primary VM cannot answer', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'Mac', os: 'macos', home: '/Users/ada' },
    hosts: [
      {
        id: 'vm-a',
        name: 'vm-a',
        state: 'reconnecting',
        daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
      },
      {
        id: 'vm-b',
        name: 'vm-b',
        state: 'connected',
        daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
      },
    ],
  });

  const opened: MachineFileRequest[] = [];
  const onOpen = (e: Event) => opened.push((e as CustomEvent<MachineFileRequest>).detail);
  window.addEventListener(OPEN_MACHINE_FILE, onOpen);
  try {
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'classify_path') {
        const req = args as { path: string; host?: string };
        if (req.host === 'vm-a') return Promise.reject('[link] vm-a is disconnected');
        if (req.host === 'vm-b') return { path: req.path, kind: 'file' };
        return { path: req.path, kind: 'missing' };
      }
      return undefined;
    });

    await act(async () =>
      root.render(
        <DaemonCapabilities value={['home_paths']}>
          <Markdown text="`/home/ada/shared.rs`" cwd="/home/ada/repo" host="vm-a" threadId="t-a" />
        </DaemonCapabilities>,
      ),
    );

    const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => chip.click());
    // Must NOT silently open vm-b's copy while vm-a is offline.
    expect(opened).toEqual([]);
    const popover = document.querySelector<HTMLDivElement>('.link-missing-popover')!;
    expect(popover).not.toBeNull();
    expect(popover.textContent).toContain('vm-a is offline');

    const openOther = [...popover.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Open copy on vm-b',
    )!;
    expect(openOther).not.toBeUndefined();
    await act(async () => openOther.click());
    expect(opened).toEqual([
      {
        path: '/home/ada/shared.rs',
        host: 'vm-b',
        location: undefined,
        threadId: 't-a',
      },
    ]);
  } finally {
    window.removeEventListener(OPEN_MACHINE_FILE, onOpen);
  }
});

it('mounts LinkContextMenu inside an open modal dialog so links inside lightboxes stay interactive', async () => {
  await act(async () =>
    root.render(
      <dialog open>
        <Markdown text="[Docs](https://docs.rs/tokio)" cwd="/repo" />
      </dialog>,
    ),
  );
  const dialog = container.querySelector<HTMLDialogElement>('dialog[open]')!;
  const link = dialog.querySelector<HTMLAnchorElement>('a.web-link')!;
  await act(async () => {
    link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
  });
  const menu = dialog.querySelector<HTMLDivElement>('.context-menu');
  expect(menu).not.toBeNull();
  expect(document.body.querySelector(':scope > .context-menu')).toBeNull();
  expect(document.body.querySelector(':scope > .action-menu')).toBeNull();
});

it('gives LinkContextMenu keyboard navigation, composer key isolation, and focus restoration via ActionMenu', async () => {
  const composerKeyEvents: string[] = [];
  await act(async () =>
    root.render(
      <div>
        <textarea
          aria-label="Composer"
          defaultValue="unsent draft"
          onKeyDown={(e) => composerKeyEvents.push(e.key)}
        />
        <Markdown text="[Docs](https://docs.rs/tokio)" cwd="/repo" />
      </div>,
    ),
  );
  const composer = container.querySelector<HTMLTextAreaElement>('textarea')!;
  const link = container.querySelector<HTMLAnchorElement>('a.web-link')!;
  await act(async () => composer.focus());
  expect(document.activeElement).toBe(composer);

  await act(async () => {
    link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
  });
  const items = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
  expect(items.length).toBeGreaterThanOrEqual(2);
  // First item is focused immediately so composer loses focus.
  expect(document.activeElement).toBe(items[0]);

  // ArrowDown moves focus inside menu without reaching composer.
  await act(async () => {
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }),
    );
  });
  expect(document.activeElement).toBe(items[1]);
  expect(composerKeyEvents).toEqual([]);

  // Escape dismisses menu and restores focus to the composer.
  await act(async () => {
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
  });
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(composer);

  // Reopen and press Enter on the first item ("Copy URL") without submitting composer.
  await act(async () => {
    link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
  });
  await act(async () => {
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
  });
  expect(copyText).toHaveBeenCalledWith('https://docs.rs/tokio');
  expect(composerKeyEvents).toEqual([]);
  expect(document.querySelector('[role="menu"]')).toBeNull();
});

it('applies rankHostsForPath() to file context-menu actions before first left-click', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'Mac', os: 'macos', home: '/Users/ada' },
    hosts: [
      {
        id: 'vm-1',
        name: 'vm-ada',
        state: 'connected',
        daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths', 'file_remote_url'] },
      },
    ],
  });
  vi.mocked(invoke).mockResolvedValue({
    url: 'https://github.com/acme/pilot/blob/abc/src/main.rs',
    forge: 'GitHub',
  });

  // 1. /home/... link in a local Mac thread routes file_remote_url to vm-1 and hides Reveal in Finder.
  await act(async () =>
    root.render(
      <DaemonCapabilities value={['home_paths', 'file_remote_url']}>
        <Markdown text="`/home/ada/repo/src/main.rs`" cwd="/Users/ada/work" host={null} />
      </DaemonCapabilities>,
    ),
  );
  const vmChip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
  await act(async () => {
    vmChip.dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }),
    );
  });
  expect(invoke).toHaveBeenCalledWith('file_remote_url', {
    path: '/home/ada/repo/src/main.rs',
    cwd: '',
    host: 'vm-1',
  });
  const vmMenuLabels = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].map(
    (b) => b.textContent,
  );
  expect(vmMenuLabels).toContain('Copy path');
  expect(vmMenuLabels).not.toContain('Reveal in Finder');

  // 2. /Users/... link in a VM thread routes file_remote_url to local Mac and offers Reveal in Finder.
  vi.mocked(invoke).mockClear();
  await act(async () =>
    root.render(
      <DaemonCapabilities value={['home_paths', 'file_remote_url']}>
        <Markdown text="`/Users/ada/notes.md`" cwd="/home/ada/repo" host="vm-1" />
      </DaemonCapabilities>,
    ),
  );
  const macChip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
  await act(async () => {
    macChip.dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }),
    );
  });
  expect(invoke).toHaveBeenCalledWith('file_remote_url', {
    path: '/Users/ada/notes.md',
    cwd: '',
  });
  const macMenuLabels = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].map(
    (b) => b.textContent,
  );
  expect(macMenuLabels).toContain('Reveal in Finder');
});

it('portals LinkHoverBar inside an open modal dialog so hover actions escape modal inertness', async () => {
  vi.useFakeTimers();
  await act(async () =>
    root.render(
      <>
        <dialog open>
          <Markdown text="[Docs](https://docs.rs/tokio)" cwd="/repo" />
        </dialog>
        <LinkHoverBar />
      </>,
    ),
  );
  const dialog = container.querySelector<HTMLDialogElement>('dialog[open]')!;
  const link = dialog.querySelector<HTMLAnchorElement>('a.web-link')!;
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  });
  await act(async () => {
    vi.advanceTimersByTime(160);
  });
  const barInDialog = dialog.querySelector<HTMLDivElement>('.link-hover-bar');
  expect(barInDialog).not.toBeNull();
  const copyBtn = barInDialog!.querySelector<HTMLButtonElement>('button[aria-label="Copy URL"]')!;
  await act(async () => copyBtn.click());
  expect(copyText).toHaveBeenCalledWith('https://docs.rs/tokio');
});

it('resolves unresolved ~/ home paths before revealing them in Finder instead of prefixing cwd', async () => {
  // 1. Uses local host home directory when available.
  setHostsForTest({
    self: { id: 'mac', name: 'Mac', os: 'macos', home: '/Users/ada' },
    hosts: [],
  });
  await act(async () => root.render(<Markdown text="`~/notes.md`" cwd="/repo" host={null} />));
  const chip = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
  await act(async () => {
    chip.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }));
  });
  const revealBtn = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
    (b) => b.textContent === 'Reveal in Finder',
  )!;
  expect(revealBtn).not.toBeUndefined();
  await act(async () => revealBtn.click());
  expect(revealItemInDir).toHaveBeenCalledExactlyOnceWith('/Users/ada/notes.md');

  // 2. Falls back to classify_path when self.home is unavailable.
  vi.mocked(revealItemInDir).mockClear();
  setHostsForTest({ self: { id: 'mac', name: 'Mac' }, hosts: [] });
  vi.mocked(invoke).mockResolvedValueOnce({ path: '/Users/ada/notes.md', kind: 'file' });
  await act(async () => {
    chip.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }));
  });
  const revealBtn2 = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
    (b) => b.textContent === 'Reveal in Finder',
  )!;
  await act(async () => revealBtn2.click());
  expect(invoke).toHaveBeenCalledWith('classify_path', { path: '~/notes.md', cwd: '/repo' });
  expect(revealItemInDir).toHaveBeenCalledExactlyOnceWith('/Users/ada/notes.md');
});

it('opens web, file, thread, and plan links on normal click while text is already selected (elsewhere or on the link) and clears the stale selection', async () => {
  const openBrowserTab = vi.fn();
  const openDocument = vi.fn();
  const openThread = vi.fn();
  const planId = '655030ad-1111-4222-8333-444455556666';
  const targetThreadId = '11111111-2222-4333-8444-555555555555';
  vi.mocked(workflow).mockImplementation(async (_thread: string, operation: string) => {
    if (operation === 'plans') {
      return {
        plans: [
          {
            id: planId,
            threadId: 'plan-owner',
            kind: 'plan',
            title: 'Rollout plan',
            summary: '',
            revision: 1,
            at: '2026-12-03T00:00:00Z',
          },
        ],
      };
    }
    return {};
  });
  vi.mocked(invoke).mockResolvedValue({ path: '/repo/src/main.rs', kind: 'file' });
  document.documentElement.dataset.mac = '1';

  await act(async () =>
    root.render(
      <OpenBrowserTab value={openBrowserTab}>
        <OpenThread value={openThread}>
          <ThreadTitles value={{ [targetThreadId]: 'Target thread' }}>
            <ThreadDirectory value={[]}>
              <Markdown
                text={`Select this prose first, then click [Docs](https://docs.rs/tokio), [main.rs](src/main.rs), [@Target thread](thread:${targetThreadId}), or [Rollout plan](plan:${planId}).`}
                cwd="/repo"
                threadId="t-1"
                openDocument={openDocument}
              />
            </ThreadDirectory>
          </ThreadTitles>
        </OpenThread>
      </OpenBrowserTab>,
    ),
  );
  await act(async () => {});

  const selectText = (phrase: string) => {
    const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
    let node = walker.nextNode() as Text | null;
    while (node && !node.data.includes(phrase)) node = walker.nextNode() as Text | null;
    if (!node) throw new Error(`Missing text "${phrase}"`);
    const start = node.data.indexOf(phrase);
    const range = document.createRange();
    range.setStart(node, start);
    range.setEnd(node, start + phrase.length);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    document.dispatchEvent(new Event('selectionchange'));
  };

  const normalClick = async (el: HTMLElement, init: MouseEventInit = {}) => {
    await act(async () => {
      const coords = {
        bubbles: true,
        cancelable: true,
        button: 0,
        clientX: 40,
        clientY: 20,
        ...init,
      };
      el.dispatchEvent(new MouseEvent('mousedown', coords));
      el.dispatchEvent(new MouseEvent('mouseup', coords));
      el.dispatchEvent(new MouseEvent('click', { ...coords, detail: 1 }));
    });
  };

  // 1. Web link opens while prose elsewhere is selected (and clears the stale selection).
  const webLink = container.querySelector<HTMLAnchorElement>('a.web-link')!;
  selectText('Select this prose');
  expect(window.getSelection()?.toString()).toBe('Select this prose');
  await normalClick(webLink);
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
  expect(window.getSelection()?.isCollapsed ?? true).toBe(true);

  // 2. Web link opens even when the stale selection is ON the link itself.
  openBrowserTab.mockClear();
  selectText('Docs');
  expect(window.getSelection()?.toString()).toBe('Docs');
  await normalClick(webLink);
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
  expect(window.getSelection()?.isCollapsed ?? true).toBe(true);

  // 3. Alt+Click quick-copies while text is selected.
  selectText('Select this prose');
  await normalClick(webLink, { altKey: true });
  expect(copyText).toHaveBeenCalledWith('https://docs.rs/tokio');

  // 4. File link opens while text is selected.
  const fileLink = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
  selectText('Select this prose');
  await normalClick(fileLink);
  expect(invoke).toHaveBeenCalledWith('classify_path', { path: 'src/main.rs', cwd: '/repo' });
  expect(window.getSelection()?.isCollapsed ?? true).toBe(true);

  // 5. Thread chip (<button>) opens while text is selected.
  const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;
  selectText('Select this prose');
  await normalClick(threadChip);
  expect(openThread).toHaveBeenCalledWith(targetThreadId);
  expect(window.getSelection()?.isCollapsed ?? true).toBe(true);

  // 6. Plan chip (<button>) opens while text is selected.
  openThread.mockClear();
  const planChip = container.querySelector<HTMLButtonElement>('button.plan-reference')!;
  selectText('Select this prose');
  await normalClick(planChip);
  expect(openThread).toHaveBeenCalledWith('plan-owner', {
    document: {
      id: `plan:${planId}`,
      kind: 'plan',
      threadId: 'plan-owner',
      artifactId: planId,
      artifactKind: 'plan',
    },
  });
  expect(window.getSelection()?.isCollapsed ?? true).toBe(true);
});

it('still suppresses accidental link activation when dragging across a link or Shift-clicking to select text', async () => {
  const openBrowserTab = vi.fn();
  const openThread = vi.fn();
  const targetThreadId = '11111111-2222-4333-8444-555555555556';
  document.documentElement.dataset.mac = '1';

  await act(async () =>
    root.render(
      <OpenBrowserTab value={openBrowserTab}>
        <OpenThread value={openThread}>
          <ThreadTitles value={{ [targetThreadId]: 'Target thread' }}>
            <Markdown
              text={`Read [Docs](https://docs.rs/tokio) or [@Target thread](thread:${targetThreadId}).`}
              cwd="/repo"
              threadId="t-1"
            />
          </ThreadTitles>
        </OpenThread>
      </OpenBrowserTab>,
    ),
  );

  const selectNodeText = (el: HTMLElement) => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
  };

  // Drag across web link (mousedown -> drag >= threshold creating selection -> mouseup -> click).
  const webLink = container.querySelector<HTMLAnchorElement>('a.web-link')!;
  await act(async () => {
    webLink.dispatchEvent(
      new MouseEvent('mousedown', {
        bubbles: true,
        button: 0,
        buttons: 1,
        clientX: 10,
        clientY: 10,
      }),
    );
    selectNodeText(webLink);
    webLink.dispatchEvent(
      new MouseEvent('mousemove', { bubbles: true, buttons: 1, clientX: 45, clientY: 10 }),
    );
    webLink.dispatchEvent(
      new MouseEvent('mouseup', { bubbles: true, button: 0, clientX: 45, clientY: 10 }),
    );
    webLink.dispatchEvent(
      new MouseEvent('click', {
        bubbles: true,
        cancelable: true,
        button: 0,
        detail: 1,
        clientX: 45,
        clientY: 10,
      }),
    );
  });
  expect(openBrowserTab).not.toHaveBeenCalled();
  expect(window.getSelection()?.toString()).toBe('Docs');

  // Flush post-mouseup reset timer, then drag across thread chip.
  await act(async () => vi.runOnlyPendingTimers());
  window.getSelection()?.removeAllRanges();

  const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;
  await act(async () => {
    threadChip.dispatchEvent(
      new MouseEvent('mousedown', {
        bubbles: true,
        button: 0,
        buttons: 1,
        clientX: 10,
        clientY: 10,
      }),
    );
    selectNodeText(threadChip);
    threadChip.dispatchEvent(
      new MouseEvent('mousemove', { bubbles: true, buttons: 1, clientX: 60, clientY: 10 }),
    );
    threadChip.dispatchEvent(
      new MouseEvent('mouseup', { bubbles: true, button: 0, clientX: 60, clientY: 10 }),
    );
    threadChip.dispatchEvent(
      new MouseEvent('click', {
        bubbles: true,
        cancelable: true,
        button: 0,
        detail: 1,
        clientX: 60,
        clientY: 10,
      }),
    );
  });
  expect(openThread).not.toHaveBeenCalled();
  expect(window.getSelection()?.toString()).toContain('Target thread');

  // Shift+Click extending an existing selection onto a link also must not activate the link.
  await act(async () => vi.runOnlyPendingTimers());
  const readText = container.querySelector('p')!.firstChild as Text;
  const startRange = document.createRange();
  startRange.setStart(readText, 0);
  startRange.setEnd(readText, 4);
  window.getSelection()!.removeAllRanges();
  window.getSelection()!.addRange(startRange);

  await act(async () => {
    webLink.dispatchEvent(
      new MouseEvent('mousedown', {
        bubbles: true,
        button: 0,
        shiftKey: true,
        clientX: 40,
        clientY: 10,
      }),
    );
    const extended = document.createRange();
    extended.setStart(readText, 0);
    extended.setEndAfter(webLink);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(extended);
    webLink.dispatchEvent(
      new MouseEvent('mouseup', {
        bubbles: true,
        button: 0,
        shiftKey: true,
        clientX: 40,
        clientY: 10,
      }),
    );
    webLink.dispatchEvent(
      new MouseEvent('click', {
        bubbles: true,
        cancelable: true,
        button: 0,
        detail: 1,
        shiftKey: true,
        clientX: 40,
        clientY: 10,
      }),
    );
  });
  expect(openBrowserTab).not.toHaveBeenCalled();
  expect(window.getSelection()?.toString()).toContain('Docs');

  // A Control-primary context press whose release is swallowed, followed by ordinary hover
  // (`buttons: 0`) and keyboard activation (`detail: 0`), must NEVER suppress opening the link.
  await act(async () => {
    webLink.dispatchEvent(
      new MouseEvent('pointerdown', {
        bubbles: true,
        button: 0,
        ctrlKey: true,
        clientX: 10,
        clientY: 10,
      }),
    );
    webLink.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        button: 0,
        ctrlKey: true,
        clientX: 10,
        clientY: 10,
      }),
    );
    window.dispatchEvent(
      new MouseEvent('mousemove', { bubbles: true, buttons: 0, clientX: 80, clientY: 10 }),
    );
    webLink.dispatchEvent(
      new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, detail: 0 }),
    );
  });
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');

  // Even after a stranded primary pointerdown without mouseup (not preceded by contextmenu),
  // ordinary hover (`buttons: 0`) cancels the stale gesture so neither keyboard nor mouse click is blocked.
  openBrowserTab.mockClear();
  selectNodeText(webLink);
  await act(async () => {
    webLink.dispatchEvent(
      new MouseEvent('pointerdown', {
        bubbles: true,
        button: 0,
        buttons: 1,
        clientX: 10,
        clientY: 10,
      }),
    );
    window.dispatchEvent(
      new MouseEvent('mousemove', { bubbles: true, buttons: 0, clientX: 90, clientY: 10 }),
    );
    webLink.dispatchEvent(
      new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, detail: 0 }),
    );
  });
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
});

it('opens chat Markdown web, PR, commit, and linked-image URLs in the system default browser on Cmd+click (macOS) and Ctrl+click (Linux/Windows) without touching the side panel', async () => {
  const openBrowserTab = vi.fn();
  const openDocument = vi.fn();
  const openThread = vi.fn();
  const openWarp = vi.fn();
  const openRiverPilot = vi.fn();
  const planId = '655030ad-1111-4222-8333-444455556666';
  const targetThreadId = '22222222-2222-4333-8444-555555555555';
  const commitSha = 'a1b2c3d';
  const commitOid = 'a1b2c3d'.padEnd(40, '0');
  const prUrl = 'https://github.com/acme/app/pull/42';
  const commitUrl = `https://github.com/acme/app/commit/${commitOid}`;

  vi.mocked(workflow).mockImplementation(async (_thread: string, operation: string) => {
    if (operation === 'plans') {
      return {
        plans: [
          {
            id: planId,
            threadId: 'plan-owner',
            kind: 'plan',
            title: 'Rollout plan',
            summary: '',
            revision: 1,
            at: '2026-12-03T00:00:00Z',
          },
        ],
      };
    }
    if (operation === 'github_commits') {
      return {
        commits: {
          [commitSha]: { oid: commitOid, headline: 'Fix link clicks' },
        },
      };
    }
    if (operation === 'pr_preview') {
      return {
        pr: {
          id: prUrl,
          url: prUrl,
          number: 42,
          title: 'Add Cmd+click external browser open',
          state: 'OPEN',
          isDraft: false,
          headRefName: 'feat/cmd-click',
          headRefOid: commitOid,
          baseRefName: 'main',
          reviewDecision: 'APPROVED',
          checks: 'passed',
          checkDetails: [],
          mergeable: 'MERGEABLE',
          mergeStateStatus: 'CLEAN',
          mergedAt: null,
        },
        note: null,
      };
    }
    return {};
  });
  vi.mocked(invoke).mockResolvedValue({ path: '/repo/src/main.rs', kind: 'file' });
  document.documentElement.dataset.mac = '';

  const platform = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  try {
    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pr_preview', 'github_commits']}>
          <OpenBrowserTab value={openBrowserTab}>
            <OpenThread value={openThread}>
              <OpenWarp value={openWarp}>
                <OpenRiverPilotLink value={openRiverPilot}>
                  <ThreadTitles value={{ [targetThreadId]: 'Target thread' }}>
                    <ThreadDirectory value={[]}>
                      <ChatMarkdown value>
                        <Markdown
                          text={[
                            'Web [Docs](https://docs.rs/tokio) and [HTTP](http://localhost:8080/health).',
                            `PR [#42](${prUrl}) and commit ${commitSha}.`,
                            'Image [![Chart](https://example.com/chart.png)](https://example.com/dashboard).',
                            `Non-web [main.rs](src/main.rs), [@Target thread](thread:${targetThreadId}), [Rollout plan](plan:${planId}), [Warp](warp:w-1), [Deep](river-pilot://thread/${targetThreadId}).`,
                          ].join('\n\n')}
                          cwd="/repo"
                          threadId="t-1"
                          repoUrl="https://github.com/acme/app"
                          openDocument={openDocument}
                        />
                        <LinkHoverBar />
                      </ChatMarkdown>
                    </ThreadDirectory>
                  </ThreadTitles>
                </OpenRiverPilotLink>
              </OpenWarp>
            </OpenThread>
          </OpenBrowserTab>
        </DaemonCapabilities>,
      ),
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });

    const clickWith = async (el: HTMLElement, init: MouseEventInit = {}) => {
      await act(async () => {
        const coords = {
          bubbles: true,
          cancelable: true,
          button: 0,
          clientX: 40,
          clientY: 20,
          ...init,
        };
        el.dispatchEvent(new MouseEvent('pointerdown', coords));
        el.dispatchEvent(new MouseEvent('mousedown', coords));
        el.dispatchEvent(new MouseEvent('pointerup', coords));
        el.dispatchEvent(new MouseEvent('mouseup', coords));
        el.dispatchEvent(new MouseEvent('click', { ...coords, detail: 1 }));
      });
    };

    const webLinks = [...container.querySelectorAll<HTMLAnchorElement>('a.web-link')];
    expect(webLinks).toHaveLength(2);
    const [httpsLink, httpLink] = webLinks;
    const prLink = container.querySelector<HTMLAnchorElement>('a.pr-reference')!;
    const commitLink = container.querySelector<HTMLAnchorElement>('a.commit-link')!;
    const imageLinkBtn = container.querySelector<HTMLButtonElement>(
      '.image-actions button[aria-label="Open link"]',
    )!;
    const fileLink = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    const threadChip = container.querySelector<HTMLButtonElement>('button.thread-mention')!;
    const planChip = container.querySelector<HTMLButtonElement>('button.plan-reference')!;
    const internalLinks = [...container.querySelectorAll<HTMLAnchorElement>('a.internal-link')];
    expect(internalLinks).toHaveLength(2);
    const [warpLink, deepLink] = internalLinks;

    // Plain click on macOS keeps existing side-panel browser-tab behavior.
    await clickWith(httpsLink);
    expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
    expect(openUrl).not.toHaveBeenCalled();

    // macOS Cmd+click on https, http, PR, commit, and linked-image opens system default browser directly.
    openBrowserTab.mockClear();
    vi.mocked(openUrl).mockClear();
    await clickWith(httpsLink, { metaKey: true });
    await clickWith(httpLink, { metaKey: true });
    await clickWith(prLink, { metaKey: true });
    await clickWith(commitLink, { metaKey: true });
    await clickWith(imageLinkBtn, { metaKey: true });
    expect(openBrowserTab).not.toHaveBeenCalled();
    expect(openUrl).toHaveBeenNthCalledWith(1, 'https://docs.rs/tokio');
    expect(openUrl).toHaveBeenNthCalledWith(2, 'http://localhost:8080/health');
    expect(openUrl).toHaveBeenNthCalledWith(3, prUrl);
    expect(openUrl).toHaveBeenNthCalledWith(4, commitUrl);
    expect(openUrl).toHaveBeenNthCalledWith(5, 'https://example.com/dashboard');

    // macOS Ctrl+click (Control-click) and Cmd+Ctrl+click must NOT treat click as external-browser open.
    openBrowserTab.mockClear();
    vi.mocked(openUrl).mockClear();
    await clickWith(httpsLink, { ctrlKey: true });
    await clickWith(prLink, { ctrlKey: true });
    await clickWith(commitLink, { ctrlKey: true });
    await clickWith(httpsLink, { metaKey: true, ctrlKey: true });
    expect(openUrl).not.toHaveBeenCalled();
    expect(openBrowserTab).toHaveBeenCalledTimes(4);

    // macOS Cmd+Alt+click still quick-copies rather than opening externally.
    openBrowserTab.mockClear();
    vi.mocked(openUrl).mockClear();
    vi.mocked(copyText).mockClear();
    await clickWith(httpsLink, { metaKey: true, altKey: true });
    expect(copyText).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
    expect(openUrl).not.toHaveBeenCalled();
    expect(openBrowserTab).not.toHaveBeenCalled();

    // Hover bar and PR preview card tooltips advertise platform-appropriate modifier hint on macOS.
    await act(async () => {
      httpsLink.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      vi.advanceTimersByTime(200);
    });
    expect(
      container
        .querySelector('.link-hover-bar button[aria-label="Open in default browser"]')
        ?.getAttribute('title'),
    ).toBe('Open in default browser (⌘-click)');

    await act(async () => {
      prLink.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      vi.advanceTimersByTime(300);
    });
    expect(
      document
        .querySelector('.pr-preview button[aria-label="Open in default browser"]')
        ?.getAttribute('title'),
    ).toBe('Open in default browser (⌘-click)');

    // Non-web links keep their existing in-app behavior on macOS Cmd+click.
    vi.mocked(openUrl).mockClear();
    await clickWith(fileLink, { metaKey: true });
    expect(openDocument).toHaveBeenCalledExactlyOnceWith('src/main.rs');
    await clickWith(threadChip, { metaKey: true });
    expect(openThread).toHaveBeenCalledWith(targetThreadId);
    await clickWith(planChip, { metaKey: true });
    expect(openThread).toHaveBeenCalledWith('plan-owner', {
      document: {
        id: `plan:${planId}`,
        kind: 'plan',
        threadId: 'plan-owner',
        artifactId: planId,
        artifactKind: 'plan',
      },
    });
    await clickWith(warpLink, { metaKey: true });
    expect(openWarp).toHaveBeenCalledExactlyOnceWith('w-1');
    await clickWith(deepLink, { metaKey: true });
    expect(openRiverPilot).toHaveBeenCalledExactlyOnceWith(
      `river-pilot://thread/${targetThreadId}`,
    );
    expect(openUrl).not.toHaveBeenCalled();

    // Linux & Windows: Ctrl+click opens in system default browser and does NOT call openBrowserTab,
    // while Meta+click is not treated as external-browser open.
    for (const nonMac of ['Linux x86_64', 'Win32']) {
      platform.mockReturnValue(nonMac);
      openBrowserTab.mockClear();
      vi.mocked(openUrl).mockClear();

      await clickWith(httpsLink, { ctrlKey: true });
      await clickWith(prLink, { ctrlKey: true });
      await clickWith(commitLink, { ctrlKey: true });
      await clickWith(imageLinkBtn, { ctrlKey: true });
      expect(openBrowserTab).not.toHaveBeenCalled();
      expect(openUrl).toHaveBeenNthCalledWith(1, 'https://docs.rs/tokio');
      expect(openUrl).toHaveBeenNthCalledWith(2, prUrl);
      expect(openUrl).toHaveBeenNthCalledWith(3, commitUrl);
      expect(openUrl).toHaveBeenNthCalledWith(4, 'https://example.com/dashboard');

      // Meta+click on Linux/Windows keeps non-external path (does not open external browser).
      openBrowserTab.mockClear();
      vi.mocked(openUrl).mockClear();
      await clickWith(httpsLink, { metaKey: true });
      expect(openUrl).not.toHaveBeenCalled();
      expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');

      // Non-web links keep existing in-app behavior on Linux/Windows Ctrl+click.
      openDocument.mockClear();
      openThread.mockClear();
      openWarp.mockClear();
      openRiverPilot.mockClear();
      vi.mocked(openUrl).mockClear();
      await clickWith(fileLink, { ctrlKey: true });
      expect(openDocument).toHaveBeenCalledExactlyOnceWith('src/main.rs');
      await clickWith(threadChip, { ctrlKey: true });
      expect(openThread).toHaveBeenCalledWith(targetThreadId);
      await clickWith(planChip, { ctrlKey: true });
      expect(openThread).toHaveBeenCalledWith('plan-owner', {
        document: {
          id: `plan:${planId}`,
          kind: 'plan',
          threadId: 'plan-owner',
          artifactId: planId,
          artifactKind: 'plan',
        },
      });
      await clickWith(warpLink, { ctrlKey: true });
      expect(openWarp).toHaveBeenCalledExactlyOnceWith('w-1');
      await clickWith(deepLink, { ctrlKey: true });
      expect(openRiverPilot).toHaveBeenCalledExactlyOnceWith(
        `river-pilot://thread/${targetThreadId}`,
      );
      expect(openUrl).not.toHaveBeenCalled();
    }

    // Hover bar and PR preview card tooltips advertise Ctrl+click on Linux/Windows.
    platform.mockReturnValue('Linux x86_64');
    await act(async () => {
      httpLink.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      vi.advanceTimersByTime(200);
    });
    expect(
      container
        .querySelector('.link-hover-bar button[aria-label="Open in default browser"]')
        ?.getAttribute('title'),
    ).toBe('Open in default browser (Ctrl+click)');

    await act(async () => {
      prLink.dispatchEvent(new MouseEvent('mouseout', { bubbles: true }));
      vi.advanceTimersByTime(300);
      prLink.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      vi.advanceTimersByTime(300);
    });
    expect(
      document
        .querySelector('.pr-preview button[aria-label="Open in default browser"]')
        ?.getAttribute('title'),
    ).toBe('Open in default browser (Ctrl+click)');
  } finally {
    platform.mockRestore();
  }
});

it('handles Cmd+click (macOS) and Ctrl+click (Linux/Windows) cleanly with stale selections while still suppressing drag-to-select across a link', async () => {
  const openBrowserTab = vi.fn();
  document.documentElement.dataset.mac = '';

  const platform = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  try {
    await act(async () =>
      root.render(
        <OpenBrowserTab value={openBrowserTab}>
          <Markdown
            text="Select this prose first, then Cmd/Ctrl+click [Docs](https://docs.rs/tokio)."
            cwd="/repo"
            threadId="t-1"
          />
        </OpenBrowserTab>,
      ),
    );

    const webLink = container.querySelector<HTMLAnchorElement>('a.web-link')!;
    const selectPhrase = (phrase: string) => {
      const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
      let node = walker.nextNode() as Text | null;
      while (node && !node.data.includes(phrase)) node = walker.nextNode() as Text | null;
      if (!node) throw new Error(`Missing "${phrase}"`);
      const start = node.data.indexOf(phrase);
      const range = document.createRange();
      range.setStart(node, start);
      range.setEnd(node, start + phrase.length);
      const selection = window.getSelection()!;
      selection.removeAllRanges();
      selection.addRange(range);
    };

    const cases: Array<{ platformName: string; modifier: MouseEventInit }> = [
      { platformName: 'MacIntel', modifier: { metaKey: true } },
      { platformName: 'Linux x86_64', modifier: { ctrlKey: true } },
    ];

    for (const { platformName, modifier } of cases) {
      platform.mockReturnValue(platformName);
      openBrowserTab.mockClear();
      vi.mocked(openUrl).mockClear();

      // 1. Zero-drag Cmd/Ctrl+click with stale selection elsewhere opens external browser & clears selection.
      selectPhrase('Select this prose');
      await act(async () => {
        const coords = {
          bubbles: true,
          cancelable: true,
          button: 0,
          clientX: 40,
          clientY: 20,
          ...modifier,
        };
        webLink.dispatchEvent(new MouseEvent('pointerdown', coords));
        webLink.dispatchEvent(new MouseEvent('mousedown', coords));
        webLink.dispatchEvent(new MouseEvent('pointerup', coords));
        webLink.dispatchEvent(new MouseEvent('mouseup', coords));
        webLink.dispatchEvent(new MouseEvent('click', { ...coords, detail: 1 }));
      });
      expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
      expect(openBrowserTab).not.toHaveBeenCalled();
      expect(window.getSelection()?.isCollapsed ?? true).toBe(true);

      // Flush post-mouseup timer before drag check.
      await act(async () => vi.runOnlyPendingTimers());
      openBrowserTab.mockClear();
      vi.mocked(openUrl).mockClear();

      // 2. Dragging across the link (even while holding Cmd on macOS or Ctrl on Linux) does NOT open either browser.
      await act(async () => {
        webLink.dispatchEvent(
          new MouseEvent('pointerdown', {
            bubbles: true,
            button: 0,
            buttons: 1,
            clientX: 10,
            clientY: 10,
            ...modifier,
          }),
        );
        selectPhrase('Docs');
        window.dispatchEvent(
          new MouseEvent('pointermove', {
            bubbles: true,
            buttons: 1,
            clientX: 60,
            clientY: 10,
            ...modifier,
          }),
        );
        window.dispatchEvent(
          new MouseEvent('pointerup', {
            bubbles: true,
            button: 0,
            clientX: 60,
            clientY: 10,
            ...modifier,
          }),
        );
        webLink.dispatchEvent(
          new MouseEvent('click', {
            bubbles: true,
            cancelable: true,
            button: 0,
            detail: 1,
            clientX: 60,
            clientY: 10,
            ...modifier,
          }),
        );
      });
      expect(openUrl).not.toHaveBeenCalled();
      expect(openBrowserTab).not.toHaveBeenCalled();
      expect(window.getSelection()?.toString()).toBe('Docs');
      await act(async () => vi.runOnlyPendingTimers());
      window.getSelection()?.removeAllRanges();
    }
  } finally {
    platform.mockRestore();
  }
});
