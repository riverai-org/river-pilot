// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { Markdown } from '../src/Markdown';
import { DaemonCapabilities } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import {
  clearWorkspaceFilesCache,
  ensureWorkspaceFiles,
  RESOLVE_WORKSPACE_BASENAMES,
  TTL_MS,
} from '../src/workspaceFiles';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn(),
  revealItemInDir: vi.fn().mockResolvedValue(undefined),
}));
vi.mock('../src/clipboard', () => ({ copyText: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report: vi.fn().mockResolvedValue(undefined),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-12-25T00:00:00Z'));
  clearWorkspaceFilesCache();
  setHostsForTest({
    self: { id: 'local', name: 'Local' },
    hosts: [],
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => vi.runOnlyPendingTimers());
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.mocked(invoke).mockReset();
});

it('batches inline-code bare filenames into one resolve_workspace_basenames RPC without calling list_workspace_files', async () => {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'resolve_workspace_basenames') {
      const { names } = args as { names: string[] };
      const table: Record<string, string | null> = {
        'Markdown.tsx': 'apps/desktop/src/Markdown.tsx',
        'README.md': 'README.md',
        'index.ts': null,
      };
      return Object.fromEntries(names.filter((n) => n in table).map((n) => [n, table[n]]));
    }
    throw new Error(`unexpected command ${command}`);
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown
          text="See `Markdown.tsx`, `Markdown.tsx:42`, `README.md`, `index.ts`, and `process.env`."
          cwd="/repo"
        />
        <Markdown text="Again `Markdown.tsx` and `README.md`." cwd="/repo" />
      </DaemonCapabilities>,
    );
  });

  const calls = vi.mocked(invoke).mock.calls;
  expect(calls.filter(([cmd]) => cmd === 'list_workspace_files')).toHaveLength(0);
  expect(calls).toHaveLength(1);
  expect(calls[0][0]).toBe('resolve_workspace_basenames');
  const payload = calls[0][1] as { cwd: string; names: string[] };
  expect(payload.cwd).toBe('/repo');
  expect([...payload.names].sort()).toEqual([
    'Markdown.tsx',
    'README.md',
    'index.ts',
    'process.env',
  ]);

  const links = [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')].map((a) => ({
    text: a.textContent,
    href: a.getAttribute('href'),
  }));
  expect(links).toEqual([
    { text: 'Markdown.tsx', href: 'apps/desktop/src/Markdown.tsx' },
    { text: 'Markdown.tsx:42', href: 'apps/desktop/src/Markdown.tsx:42' },
    { text: 'README.md', href: 'README.md' },
    { text: 'Markdown.tsx', href: 'apps/desktop/src/Markdown.tsx' },
    { text: 'README.md', href: 'README.md' },
  ]);
});

it('caches resolved basenames and workspace listings for 5 minutes (TTL_MS)', async () => {
  expect(TTL_MS).toBe(5 * 60_000);
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'resolve_workspace_basenames') {
      return { 'Markdown.tsx': 'apps/desktop/src/Markdown.tsx' };
    }
    if (command === 'list_workspace_files') {
      const known = (args as { known?: string }).known;
      if (known === 'etag-1') return { etag: 'etag-1', unchanged: true };
      return { etag: 'etag-1', paths: ['apps/desktop/src/Markdown.tsx'] };
    }
    return null;
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text="Check `Markdown.tsx` and `missing.ts`." cwd="/repo-a" />
      </DaemonCapabilities>,
    );
  });
  expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);

  // Switch away and back within 5 minutes: cached hits and misses skip RPCs.
  await act(async () => {
    root.render(<div />);
  });
  vi.advanceTimersByTime(4 * 60_000 + 59_000);
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text="Check `Markdown.tsx` and `missing.ts`." cwd="/repo-a" />
      </DaemonCapabilities>,
    );
  });
  expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);

  // Past 5 minutes, remounting refreshes in the background.
  await act(async () => {
    root.render(<div />);
  });
  vi.advanceTimersByTime(2_000);
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text="Check `Markdown.tsx`." cwd="/repo-a" />
      </DaemonCapabilities>,
    );
  });
  expect(vi.mocked(invoke)).toHaveBeenCalledTimes(2);

  // Full listing cache also respects the 5-minute TTL and revalidates by etag after expiry.
  await ensureWorkspaceFiles('/repo-b', null);
  vi.advanceTimersByTime(4 * 60_000 + 59_000);
  await ensureWorkspaceFiles('/repo-b', null);
  const listCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'list_workspace_files');
  expect(listCalls).toHaveLength(1);
  vi.advanceTimersByTime(2_000);
  await ensureWorkspaceFiles('/repo-b', null);
  const listCallsAfter = vi
    .mocked(invoke)
    .mock.calls.filter(([cmd]) => cmd === 'list_workspace_files');
  expect(listCallsAfter).toHaveLength(2);
  expect(listCallsAfter[1][1]).toEqual({ cwd: '/repo-b', known: 'etag-1' });
});

it('falls back directly to list_workspace_files when the daemon lacks resolve_workspace_basenames', async () => {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'list_workspace_files') {
      return {
        etag: 'old-1',
        paths: ['apps/desktop/src/Markdown.tsx', 'a/index.ts', 'b/index.ts'],
      };
    }
    throw new Error(`old daemon does not support ${command}`);
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={['home_paths']}>
        <Markdown text="Check `Markdown.tsx` and `index.ts`." cwd="/repo" />
      </DaemonCapabilities>,
    );
  });

  const commands = vi.mocked(invoke).mock.calls.map(([cmd]) => cmd);
  expect(commands).toEqual(['list_workspace_files']);
  const links = [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')];
  expect(links).toHaveLength(1);
  expect(links[0].getAttribute('href')).toBe('apps/desktop/src/Markdown.tsx');
});

it('falls back to list_workspace_files when capabilities are not yet known and the RPC fails', async () => {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'resolve_workspace_basenames') {
      throw new Error('unknown variant `resolve_workspace_basenames`');
    }
    if (command === 'list_workspace_files') {
      return ['apps/desktop/src/Markdown.tsx'];
    }
    return null;
  });

  await act(async () => {
    root.render(<Markdown text="Check `Markdown.tsx`." cwd="/repo" />);
  });

  const commands = vi.mocked(invoke).mock.calls.map(([cmd]) => cmd);
  expect(commands).toEqual(['resolve_workspace_basenames', 'list_workspace_files']);
  const links = [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')];
  expect(links).toHaveLength(1);
  expect(links[0].getAttribute('href')).toBe('apps/desktop/src/Markdown.tsx');

  // Subsequent workspace on the same host skips the unsupported RPC directly.
  vi.mocked(invoke).mockClear();
  await act(async () => {
    root.render(<Markdown text="Check `Markdown.tsx`." cwd="/repo-2" />);
  });
  expect(vi.mocked(invoke).mock.calls.map(([cmd]) => cmd)).toEqual(['list_workspace_files']);
});

it('uses resolve_workspace_basenames locally while falling back for an older linked peer', async () => {
  setHostsForTest({
    self: { id: 'local', name: 'Local' },
    hosts: [
      {
        id: 'old-vm',
        name: 'Old VM',
        state: 'connected',
        daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
      },
    ],
  });

  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'resolve_workspace_basenames') {
      return { 'Markdown.tsx': 'apps/desktop/src/Markdown.tsx' };
    }
    if (command === 'list_workspace_files') {
      return { etag: 'vm-1', paths: ['src/worker.rs'] };
    }
    throw new Error(`unexpected ${command}`);
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text="Local `Markdown.tsx`" cwd="/local/repo" host={null} />
        <Markdown text="Remote `worker.rs`" cwd="/home/ada/repo" host="old-vm" />
      </DaemonCapabilities>,
    );
  });

  expect(vi.mocked(invoke)).toHaveBeenCalledWith('resolve_workspace_basenames', {
    cwd: '/local/repo',
    names: ['Markdown.tsx'],
  });
  expect(vi.mocked(invoke)).toHaveBeenCalledWith('list_workspace_files', {
    cwd: '/home/ada/repo',
    host: 'old-vm',
    known: '',
  });
  const hrefs = [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')].map((a) =>
    a.getAttribute('href'),
  );
  expect(hrefs).toEqual(['apps/desktop/src/Markdown.tsx', 'src/worker.rs']);
});

it('supersedes an expired full listing when a fresher resolve_workspace_basenames reply arrives', async () => {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'list_workspace_files') {
      return { etag: 'full-1', paths: ['old/Target.tsx', 'Gone.tsx'] };
    }
    if (command === 'resolve_workspace_basenames') {
      return { 'Target.tsx': 'new/Target.tsx' };
    }
    throw new Error(`unexpected ${command}`);
  });

  // File picker / @-mention populates the full listing at t=0.
  await ensureWorkspaceFiles('/repo-move', null);
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text="See `Target.tsx` and `Gone.tsx`." cwd="/repo-move" />
      </DaemonCapabilities>,
    );
  });
  expect(
    [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')].map((a) =>
      a.getAttribute('href'),
    ),
  ).toEqual(['old/Target.tsx', 'Gone.tsx']);

  // After TTL expires, remounting triggers resolve_workspace_basenames; its fresher
  // reply must supersede the stale full listing for both moved and removed files.
  await act(async () => {
    root.render(<div />);
  });
  vi.advanceTimersByTime(TTL_MS + 1_000);
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text="See `Target.tsx` and `Gone.tsx`." cwd="/repo-move" />
      </DaemonCapabilities>,
    );
  });
  expect(
    [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')].map((a) =>
      a.getAttribute('href'),
    ),
  ).toEqual(['new/Target.tsx']);

  // A subsequent failed full-list refresh (e.g. connection blip while opening the picker)
  // must not advance data freshness or restore the stale `old/Target.tsx` / `Gone.tsx` links.
  vi.advanceTimersByTime(1_000);
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'list_workspace_files') {
      throw new Error('daemon disconnected');
    }
    throw new Error(`unexpected ${command}`);
  });
  await act(async () => {
    await ensureWorkspaceFiles('/repo-move', null, true);
  });
  expect(
    [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')].map((a) =>
      a.getAttribute('href'),
    ),
  ).toEqual(['new/Target.tsx']);
});

it('splits basename batches at the 1,000-name daemon limit so tail names resolve instead of caching as missing', async () => {
  const names = Array.from({ length: 1_005 }, (_, i) => `File${i}.ts`);
  const tailName = names[1_004];
  const seenBatches: number[] = [];

  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'resolve_workspace_basenames') {
      const batch = (args as { names: string[] }).names;
      seenBatches.push(batch.length);
      // Mirror the daemon's 1,000-name cap to prove chunking is required for tailName.
      const accepted = batch.slice(0, 1_000);
      return accepted.includes(tailName) ? { [tailName]: `src/${tailName}` } : {};
    }
    throw new Error(`unexpected ${command}`);
  });

  const text = names.map((name) => `\`${name}\``).join(' ');
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[RESOLVE_WORKSPACE_BASENAMES]}>
        <Markdown text={text} cwd="/repo-large" />
      </DaemonCapabilities>,
    );
  });

  expect(seenBatches).toEqual([1_000, 5]);
  const links = [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')];
  expect(links).toHaveLength(1);
  expect(links[0].getAttribute('href')).toBe(`src/${tailName}`);
});
