// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl, revealItemInDir } from '@tauri-apps/plugin-opener';
import { FileLink, Markdown } from '../src/Markdown';
import { copyText } from '../src/clipboard';
import { DaemonCapabilities, FileHost } from '../src/hooks';
import { setHostsForTest, type HostLink } from '../src/hosts';
import { LinkError } from '../src/linkError';
import { report } from '../src/report';
import { Toast } from '../src/Toast';
import { clearRemoteFileUrlCache } from '../src/linkActions';
import {
  getAlternateHost,
  OPEN_MACHINE_FILE,
  recordAlternateHost,
  type MachineFileRequest,
} from '../src/workspace';
import { clearWorkspaceFilesCache, setWorkspaceFilesForTest } from '../src/workspaceFiles';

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
const openDocument = vi.fn();
/** The files chips asked the workspace pane to open from a machine of their choosing. */
let machineFiles: MachineFileRequest[] = [];
const openOnMachine = (event: Event) =>
  machineFiles.push((event as CustomEvent<MachineFileRequest>).detail);

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.useFakeTimers();
  clearRemoteFileUrlCache();
  clearWorkspaceFilesCache();
  linkVm(['home_paths', 'file_remote_url']);
  machineFiles = [];
  hub = ['home_paths', 'file_remote_url'];
  window.addEventListener(OPEN_MACHINE_FILE, openOnMachine);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  window.removeEventListener(OPEN_MACHINE_FILE, openOnMachine);
  await act(async () => vi.runOnlyPendingTimers());
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

/** Links vm-build; `capabilities` are what its daemon's hello listed, none when absent. */
function linkVm(capabilities?: string[]) {
  const vm: HostLink = { id: 'vm', name: 'vm-build', state: 'connected' };
  setHostsForTest({
    self: { id: 'mac', name: 'Mac' },
    hosts: [capabilities ? { ...vm, daemon: { capabilities } } : vm],
  });
}

/** What this window's daemon listed in its hello. */
let hub: string[] = [];

/** Renders `text` as a message of thread `thread-1`, its files on `host`. */
async function render(text: string, cwd = '/repo', host: string | null = null) {
  await act(async () =>
    root.render(
      <DaemonCapabilities value={hub}>
        <Markdown
          text={text}
          cwd={cwd}
          host={host}
          threadId="thread-1"
          openDocument={openDocument}
        />
        <Toast />
      </DaemonCapabilities>,
    ),
  );
  return container.querySelector<HTMLAnchorElement>('a.file-reference')!;
}

/** What the chips reported to thread `thread-1`'s agent. */
const reported = () =>
  vi.mocked(report).mock.calls.map(([error, threadId]) => {
    expect(threadId).toBe('thread-1');
    return String(error);
  });

/** Renders `text` as a message of a thread on vm-build, working in its checkout. */
const renderOnVm = (text: string) => render(text, '/home/me/code/project', 'vm');

/** Answers `classify_path` as vm-build and this machine would: a path's info, or the error
 * text a failed command rejects with; and `path_hash` with `hashes`, the SHA-256 of each
 * machine's copy (`null` when it has none to give). */
function machinesAnswer(
  answers: { vm: object | string; here: object | string },
  hashes: { vm?: string | null; here?: string | null } = {},
) {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const vm = (args as { host?: string }).host === 'vm';
    if (command === 'path_hash') return { hash: (vm ? hashes.vm : hashes.here) ?? null };
    const answer = vm ? answers.vm : answers.here;
    if (typeof answer === 'string' || answer instanceof Error) throw answer;
    return answer;
  });
}

/** The `path_hash` calls made, by machine: `vm`, or `here` for this one. */
const hashCalls = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'path_hash')
    .map(([, args]) => ((args as { host?: string }).host === 'vm' ? 'vm' : 'here'));

/** vm-build and this window's daemon both answer `path_hash`. */
const bothHash = () => {
  linkVm(['home_paths', 'path_hash']);
  hub = ['home_paths', 'path_hash'];
};

const vmAnswer = { path: '/home/me/notes/answer.md', kind: 'file' };
const macAnswer = { path: '/Users/me/notes/answer.md', kind: 'file' };
const otherCopy = () =>
  [...document.querySelectorAll<HTMLButtonElement>('.link-missing-popover button')].find((button) =>
    button.textContent?.startsWith('Open copy on'),
  );

it.each(['`src/main.rs:12:3`', '[source](src/main.rs:12:3)'])(
  'opens regular files and preserves locations: %s',
  async (text) => {
    vi.mocked(invoke).mockResolvedValue({ path: '/repo/src/main.rs', kind: 'file' });
    const chip = await render(text);
    expect(invoke).not.toHaveBeenCalled();
    await act(async () => chip.click());
    expect(invoke).toHaveBeenCalledExactlyOnceWith('classify_path', {
      path: 'src/main.rs',
      cwd: '/repo',
    });
    expect(openDocument).toHaveBeenCalledExactlyOnceWith('src/main.rs:12:3');
    expect(copyText).not.toHaveBeenCalled();
  },
);

it('opens unmodified repo files in the side panel on left-click, never hijacking to GitHub', async () => {
  vi.mocked(invoke).mockResolvedValue({
    path: '/repo/src/main.rs',
    kind: 'file',
    github: 'https://github.com/acme/widgets/blob/abc/src/main.rs',
  });
  const chip = await render('`src/main.rs:12:3`');
  await act(async () => chip.click());
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('src/main.rs:12:3');
  expect(openUrl).not.toHaveBeenCalled();
});

it('resolves Open on GitHub lazily in the right-click menu without blocking Copy path', async () => {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'file_remote_url') {
      return {
        url: 'https://github.com/acme/widgets/blob/abc/src/main.rs',
        forge: 'GitHub',
      };
    }
    return { path: '/repo/src/main.rs', kind: 'file' };
  });
  const chip = await render('`src/main.rs:12:3`');
  await act(async () =>
    chip.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 1, clientY: 1 })),
  );
  const items = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
  expect(items.map((item) => item.textContent)).toEqual([
    'Copy path',
    'Copy path with line',
    'Open in side panel',
    'Open on GitHub',
    'Reveal in Finder',
  ]);
  expect(items[0].disabled).toBe(false);
  const githubItem = items.find((item) => item.textContent === 'Open on GitHub')!;
  await act(async () => githubItem.click());
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(
    'https://github.com/acme/widgets/blob/abc/src/main.rs#L12',
  );
  expect(openDocument).not.toHaveBeenCalled();
});

it.each([
  '`/repo/directory`',
  '`./directory`',
  '[folder](directory)',
  '[folder](file:///repo/directory)',
])('copies directory paths without opening documents: %s', async (text) => {
  vi.mocked(invoke).mockResolvedValue({ path: '/repo/directory', kind: 'directory' });
  const chip = await render(text);
  await act(async () => chip.click());
  expect(copyText).toHaveBeenCalledExactlyOnceWith('/repo/directory');
  expect(openDocument).not.toHaveBeenCalled();
  expect(document.querySelector('.toast')?.textContent).toBe('Copied');
  expect(report).not.toHaveBeenCalled();
  await act(async () => vi.advanceTimersByTime(1800));
  expect(document.querySelector('.toast')).toBeNull();
});

it('reports where it looked for a path no machine has to the thread, and rechecks on the next click', async () => {
  vi.mocked(invoke).mockResolvedValueOnce({ path: '/repo/missing', kind: 'missing' });
  const chip = await render('[missing](missing)');
  await act(async () => chip.click());
  const [error] = reported();
  expect(error).toContain('/repo/missing');
  expect(error).toContain('Mac');
  expect(chip.getAttribute('aria-busy')).toBe('false');
  expect(chip.textContent).toBe('missing');
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(copyText).not.toHaveBeenCalled();
  expect(document.querySelector('.toast')).toBeNull();
  expect(openDocument).not.toHaveBeenCalled();
  vi.mocked(invoke).mockResolvedValueOnce({ path: '/repo/missing', kind: 'file' });
  await act(async () => chip.click());
  expect(openDocument).toHaveBeenCalledWith('missing');
  expect(report).toHaveBeenCalledTimes(1);
});

it('looks up a local path in a local thread on this machine alone', async () => {
  vi.mocked(invoke).mockResolvedValue({ path: '/repo/notes.md', kind: 'file' });
  const chip = await render('`/repo/notes.md`');
  await act(async () => chip.click());
  expect(invoke).toHaveBeenCalledExactlyOnceWith('classify_path', {
    path: '/repo/notes.md',
    cwd: '/repo',
  });
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('/repo/notes.md');
  expect(machineFiles).toEqual([]);
});

it("opens a remote thread's ~ path from its host, which reads ~ as its own home", async () => {
  machinesAnswer({ vm: vmAnswer, here: { ...macAnswer, kind: 'missing' } });
  const chip = await renderOnVm(
    'The Cecelia answer is complete (`~/notes/cecelia-metrics/answer.md`).',
  );
  await act(async () => chip.click());
  // The host expands ~ itself, so the path goes as written, from the thread's workspace there.
  expect(invoke).toHaveBeenCalledWith('classify_path', {
    path: '~/notes/cecelia-metrics/answer.md',
    cwd: '/home/me/code/project',
    host: 'vm',
  });
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('~/notes/cecelia-metrics/answer.md');
  expect(machineFiles).toEqual([]);
  expect(report).not.toHaveBeenCalled();
  expect(otherCopy()).toBeUndefined();
  expect(copyText).not.toHaveBeenCalled();
});

it("opens a remote thread's absolute path from its host, at the line it names", async () => {
  machinesAnswer({ vm: vmAnswer, here: { ...macAnswer, kind: 'missing' } });
  const chip = await renderOnVm('[answer](/home/me/notes/answer.md#L4)');
  await act(async () => chip.click());
  expect(invoke).toHaveBeenCalledWith('classify_path', {
    path: '/home/me/notes/answer.md',
    cwd: '/home/me/code/project',
    host: 'vm',
  });
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('/home/me/notes/answer.md#L4');
  expect(machineFiles).toEqual([]);
  expect(report).not.toHaveBeenCalled();
});

it("looks up a remote thread's workspace path on its host alone", async () => {
  machinesAnswer({
    vm: { ...vmAnswer, path: '/home/me/code/project/src/main.rs' },
    here: macAnswer,
  });
  const chip = await renderOnVm('`src/main.rs:12`');
  await act(async () => chip.click());
  expect(invoke).toHaveBeenCalledExactlyOnceWith('classify_path', {
    path: 'src/main.rs',
    cwd: '/home/me/code/project',
    host: 'vm',
  });
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('src/main.rs:12');
});

it("opens this machine's copy when the thread's host answers it has no such file", async () => {
  machinesAnswer({ vm: { ...vmAnswer, kind: 'missing' }, here: macAnswer });
  const chip = await renderOnVm('`~/notes/answer.md:7`');
  await act(async () => chip.click());
  expect(invoke).toHaveBeenCalledWith('classify_path', { path: '~/notes/answer.md', cwd: '' });
  expect(openDocument).not.toHaveBeenCalled();
  expect(machineFiles).toEqual([
    {
      path: '/Users/me/notes/answer.md',
      host: null,
      location: { line: 7, column: 1 },
      threadId: 'thread-1',
    },
  ]);
  expect(report).not.toHaveBeenCalled();
  expect(chip.getAttribute('aria-busy')).toBe('false');
});

/** What a daemon from before `home_paths` answers for `~/notes/answer.md`: a `~` folder in the
 * workspace, where nothing is. */
const oldDaemonAnswer = { path: '/home/me/code/project/~/notes/answer.md', kind: 'missing' };

it.each([
  {
    reason: 'its link drops',
    set: () => {},
    vm: '[link] the connection to vm-build dropped',
    says: undefined,
    offered: true,
  },
  {
    reason: 'fails the lookup',
    set: () => {},
    vm: 'permission denied',
    says: 'permission denied',
    offered: true,
  },
  {
    // Asked, it would answer for a `~` folder in the workspace, and this machine's copy would open.
    reason: 'runs a daemon from before home_paths',
    set: () => linkVm(['pull']),
    vm: oldDaemonAnswer,
    says: 'update River Pilot',
    offered: true,
  },
  {
    reason: 'has not said what its daemon runs',
    set: () => linkVm(),
    vm: oldDaemonAnswer,
    says: undefined,
    offered: true,
  },
  {
    reason: 'is known but this window has not heard from its own daemon',
    set: () => {
      linkVm(['pull']);
      hub = [];
    },
    vm: oldDaemonAnswer,
    says: undefined,
    // Nor is this machine's daemon asked: it may predate home_paths too.
    offered: false,
  },
])(
  "opens neither copy of a ~ path, and offers this machine's, when the thread's host $reason",
  async ({ set, vm, says, offered }) => {
    set();
    machinesAnswer({ vm, here: macAnswer });
    const chip = await renderOnVm('`~/notes/answer.md:7`');
    await act(async () => chip.click());
    expect(openDocument).not.toHaveBeenCalled();
    expect(machineFiles).toEqual([]);
    if (says) expect(reported()).toEqual([expect.stringContaining(says)]);
    // A dead link, or one not up yet, is the status bar's to show, not the agent's to fix.
    else expect(report).not.toHaveBeenCalled();
    expect(chip.getAttribute('aria-busy')).toBe('false');
    const offer = otherCopy();
    if (offered) {
      await act(async () => offer!.click());
      expect(machineFiles).toEqual([
        {
          path: '/Users/me/notes/answer.md',
          host: null,
          location: { line: 7, column: 1 },
          threadId: 'thread-1',
        },
      ]);
    } else expect(offer).toBeUndefined();
  },
);

it('still asks a host from before home_paths about an absolute path', async () => {
  linkVm(['pull']);
  hub = ['pull', 'home_paths'];
  machinesAnswer({ vm: vmAnswer, here: { ...macAnswer, kind: 'missing' } });
  const chip = await renderOnVm('`/home/me/notes/answer.md`');
  await act(async () => chip.click());
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('/home/me/notes/answer.md');
  expect(report).not.toHaveBeenCalled();
});

it("reports a ~ path this machine's daemon is too old to look up, asking it nothing", async () => {
  hub = ['pull'];
  const chip = await render('`~/notes/answer.md`');
  await act(async () => chip.click());
  expect(invoke).not.toHaveBeenCalled();
  expect(openDocument).not.toHaveBeenCalled();
  const [error] = reported();
  expect(error).toContain('Mac');
  expect(error).toContain('update River Pilot');
});

it('names both machines and both paths when neither has the file', async () => {
  machinesAnswer({
    vm: { ...vmAnswer, kind: 'missing' },
    here: { ...macAnswer, kind: 'missing' },
  });
  const chip = await renderOnVm('`~/notes/answer.md`');
  await act(async () => chip.click());
  const [error] = reported();
  for (const named of ['vm-build', vmAnswer.path, 'Mac', macAnswer.path])
    expect(error).toContain(named);
  expect(openDocument).not.toHaveBeenCalled();
  expect(machineFiles).toEqual([]);
  expect(otherCopy()).toBeUndefined();
  expect(copyText).not.toHaveBeenCalled();
  expect(chip.getAttribute('aria-busy')).toBe('false');
});

it.each([
  { host: 'has no such file', vm: { ...vmAnswer, kind: 'missing' }, says: vmAnswer.path },
  { host: 'fails the lookup', vm: 'timed out', says: 'timed out' },
])(
  "reports this machine's failed lookup too when the thread's host $host",
  async ({ vm, says }) => {
    machinesAnswer({ vm, here: 'permission denied' });
    const chip = await renderOnVm('`~/notes/answer.md`');
    await act(async () => chip.click());
    const [error] = reported();
    expect(error).toContain(says);
    expect(error).toContain('Mac');
    expect(error).toContain('permission denied');
    expect(openDocument).not.toHaveBeenCalled();
    expect(machineFiles).toEqual([]);
    expect(otherCopy()).toBeUndefined();
  },
);

/** This machine's lookup failing because the link to its daemon is down, in either form. */
const localLinkDown = [
  { form: 'a [link] error', here: '[link] The link to this machine closed' },
  { form: 'a LinkError', here: new LinkError('The link to this machine closed') },
];

it.each(localLinkDown)(
  "reports nothing when the thread's host has no such file and this machine's link is down ($form)",
  async ({ here }) => {
    machinesAnswer({ vm: { ...vmAnswer, kind: 'missing' }, here });
    const chip = await renderOnVm('`~/notes/answer.md`');
    await act(async () => chip.click());
    expect(report).not.toHaveBeenCalled();
    expect(openDocument).not.toHaveBeenCalled();
    expect(machineFiles).toEqual([]);
    expect(otherCopy()).toBeUndefined();
    expect(copyText).not.toHaveBeenCalled();
    expect(chip.getAttribute('aria-busy')).toBe('false');
  },
);

it.each(localLinkDown)(
  "leaves this machine's dead link out of the report of the host's failure ($form)",
  async ({ here }) => {
    machinesAnswer({ vm: 'timed out', here });
    const chip = await renderOnVm('`~/notes/answer.md`');
    await act(async () => chip.click());
    const [error] = reported();
    expect(error).toContain('timed out');
    expect(error).not.toContain('looking on');
    expect(error).not.toContain('link to this machine');
  },
);

it('opens the host copy immediately when both machines hold a dual-host file and records alternateHost without hashing', async () => {
  bothHash();
  recordAlternateHost('vm', vmAnswer.path, undefined);
  machinesAnswer({ vm: vmAnswer, here: macAnswer });
  const chip = await renderOnVm('`~/notes/answer.md:7`');
  await act(async () => chip.click());
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('~/notes/answer.md:7');
  expect(hashCalls()).toEqual([]);
  expect(machineFiles).toEqual([]);
  expect(container.querySelector('.file-reference-checking')).toBeNull();
  expect(container.querySelector('.file-reference-other')).toBeNull();
  expect(getAlternateHost('vm', vmAnswer.path)).toEqual({
    host: null,
    path: '/Users/me/notes/answer.md',
  });
  expect(report).not.toHaveBeenCalled();
});

it('copies path immediately on right-click without running classify_path or offering Finder on a remote host', async () => {
  vi.mocked(invoke).mockResolvedValue(null);
  const chip = await renderOnVm('`~/notes/`');
  await act(async () =>
    chip.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 1, clientY: 1 })),
  );
  expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'classify_path')).toEqual(
    [],
  );
  const items = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
  expect(items.map((item) => item.textContent)).toEqual(['Copy path', 'Open in side panel']);
  expect(items[0].disabled).toBe(false);
  await act(async () => items[0].click());
  expect(copyText).toHaveBeenCalledExactlyOnceWith('~/notes/');
});

it("drops a pending lookup when the chip's host changes", async () => {
  let resolve!: (value: unknown) => void;
  vi.mocked(invoke).mockReturnValue(
    new Promise((done) => {
      resolve = done;
    }),
  );
  const original = await renderOnVm('`notes/answer.md`');
  await act(async () => original.click());
  const replacement = await render('`notes/answer.md`', '/home/me/code/project', null);
  await act(async () => resolve({ path: '/home/me/code/project/notes/answer.md', kind: 'file' }));
  expect(openDocument).not.toHaveBeenCalled();
  expect(replacement.getAttribute('aria-busy')).toBe('false');
});

it("drops a pending lookup when a tool call's file link changes its path", async () => {
  let resolve!: (value: unknown) => void;
  vi.mocked(invoke).mockReturnValue(
    new Promise((done) => {
      resolve = done;
    }),
  );
  const link = (path: string) =>
    act(async () =>
      root.render(
        <FileHost value={null}>
          <FileLink path={path} cwd="/repo" openDocument={openDocument}>
            {path}
          </FileLink>
        </FileHost>,
      ),
    );
  await link('one.md');
  await act(async () => container.querySelector<HTMLAnchorElement>('a.file-reference')!.click());
  await link('two.md');
  await act(async () => resolve({ path: '/repo/one.md', kind: 'file' }));
  expect(openDocument).not.toHaveBeenCalled();
});

it('stays busy until a copy it started finishes, so a second click waits for it', async () => {
  vi.mocked(invoke).mockResolvedValue({ path: '/repo/directory', kind: 'directory' });
  let copied!: () => void;
  vi.mocked(copyText).mockReturnValueOnce(
    new Promise((done) => {
      copied = done;
    }),
  );
  const chip = await render('`./directory`');
  await act(async () => chip.click());
  expect(chip.getAttribute('aria-busy')).toBe('true');
  await act(async () => chip.click());
  expect(invoke).toHaveBeenCalledTimes(1);
  await act(async () => copied());
  expect(chip.getAttribute('aria-busy')).toBe('false');
  expect(document.querySelector('.toast')?.textContent).toBe('Copied');
});

it('shows a delayed border shimmer without Checking text and does not claim a failed clipboard write succeeded', async () => {
  let resolve!: (value: unknown) => void;
  vi.mocked(invoke).mockReturnValueOnce(
    new Promise((done) => {
      resolve = done;
    }),
  );
  const chip = await render('`./directory`');
  await act(async () => chip.click());
  expect(chip.getAttribute('aria-busy')).toBe('true');
  expect(chip.textContent).toBe('./directory');
  expect(chip.getAttribute('data-resolving')).toBeNull();
  await act(async () => vi.advanceTimersByTime(80));
  expect(chip.getAttribute('data-resolving')).toBe('true');
  expect(chip.textContent).toBe('./directory');
  expect(copyText).not.toHaveBeenCalled();
  await act(async () => chip.click());
  expect(invoke).toHaveBeenCalledTimes(1);
  vi.mocked(copyText).mockRejectedValueOnce(new Error('clipboard unavailable'));
  await act(async () => resolve({ path: '/repo/directory', kind: 'directory' }));
  expect(chip.getAttribute('data-resolving')).toBeNull();
  expect(reported()).toEqual([expect.stringContaining('clipboard unavailable')]);
  expect(document.querySelector('.toast')).toBeNull();
  expect(openDocument).not.toHaveBeenCalled();
});

it.each([
  ['[path](second)', '/repo'],
  ['[path](first)', '/other'],
])('discards pending clicks when the chip target changes to %s in %s', async (text, cwd) => {
  let resolve!: (value: unknown) => void;
  vi.mocked(invoke).mockReturnValueOnce(
    new Promise((done) => {
      resolve = done;
    }),
  );
  const original = await render('[path](first)');
  await act(async () => original.click());
  const replacement = await render(text, cwd);
  await act(async () => resolve({ path: '/repo/first', kind: 'directory' }));
  expect(copyText).not.toHaveBeenCalled();
  expect(openDocument).not.toHaveBeenCalled();
  expect(replacement.getAttribute('aria-busy')).toBe('false');
  expect(document.querySelector('.toast')).toBeNull();
});

it('reports stat errors to the thread rather than claiming the path is missing', async () => {
  vi.mocked(invoke).mockRejectedValueOnce(new Error('permission denied'));
  const chip = await render('`./directory`');
  await act(async () => chip.click());
  const [error] = reported();
  expect(error).toContain('permission denied');
  expect(error).not.toContain('not found');
  expect(copyText).not.toHaveBeenCalled();
  expect(openDocument).not.toHaveBeenCalled();
});

it.each(['/repo', '/repo:local', 'devbox:/repo'])(
  'offers Finder only for local workspaces without blocking right-click on classify_path: %s',
  async (cwd) => {
    vi.mocked(invoke).mockResolvedValue(null);
    const chip = await render('`./directory`', cwd);
    await act(async () =>
      chip.dispatchEvent(
        new MouseEvent('contextmenu', { bubbles: true, clientX: 100, clientY: 100 }),
      ),
    );
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'classify_path')).toEqual(
      [],
    );
    expect(copyText).not.toHaveBeenCalled();
    const buttons = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
    expect(buttons[0].textContent).toBe('Copy path');
    const finder = buttons.find((button) => button.textContent === 'Reveal in Finder');
    if (cwd.startsWith('/')) {
      expect(finder).toBeDefined();
      await act(async () => finder!.click());
      expect(revealItemInDir).toHaveBeenCalledWith(`${cwd}/directory`);
    } else {
      expect(finder).toBeUndefined();
      await act(async () => buttons[0].click());
      expect(copyText).toHaveBeenCalledWith('./directory');
    }
    expect(openDocument).not.toHaveBeenCalled();
  },
);

it('shows 34.182.168.14 in inline code as plain code that looks nothing up when clicked', async () => {
  expect(await render('The VM is at `34.182.168.14`.')).toBeNull();
  const code = container.querySelector('code')!;
  expect(code.textContent).toBe('34.182.168.14');
  expect(code.closest('a, .file-reference')).toBeNull();
  await act(async () => code.click());
  expect(invoke).not.toHaveBeenCalled();
  expect(report).not.toHaveBeenCalled();
  expect(openDocument).not.toHaveBeenCalled();
});

it.each([
  '127.0.0.1',
  '::1',
  '2001:db8::1',
  '[2001:db8::1]',
  '10.0.0.1:8080',
  '[::1]:443',
  '0.0.0.0/0',
  '10.0.0.0/8',
  '2001:db8::/32',
])('shows IP address %s in inline code as plain code', async (address) => {
  expect(await render(`Reach \`${address}\`.`)).toBeNull();
  const code = container.querySelector('code')!;
  expect(code.textContent).toBe(address);
  expect(code.closest('a, .file-reference')).toBeNull();
});

it.each(['viewer.acme-amd-api.mad.internal:8000', 'admin-build-rust.tail1b2c3d.ts.net:443'])(
  'shows host %s in inline code as plain code that looks nothing up when clicked',
  async (host) => {
    expect(await render(`The viewer is at \`${host}\`.`)).toBeNull();
    const code = container.querySelector('code')!;
    expect(code.textContent).toBe(host);
    expect(code.closest('a, .file-reference')).toBeNull();
    await act(async () => code.click());
    expect(invoke).not.toHaveBeenCalled();
    expect(report).not.toHaveBeenCalled();
    expect(openDocument).not.toHaveBeenCalled();
  },
);

it.each([
  'api.example.com:443',
  'foo.svc.cluster.local:8080',
  'db.lan:5432',
  'printer.local:631',
  'localhost:3000',
])('shows host with port %s in inline code as plain code', async (host) => {
  expect(await render(`Reach \`${host}\`.`)).toBeNull();
  const code = container.querySelector('code')!;
  expect(code.textContent).toBe(host);
  expect(code.closest('a, .file-reference')).toBeNull();
});

it.each([
  ['foo.rs:12', 'foo.rs'],
  ['x.rs:12', 'x.rs'],
  ['notes.md:3', 'notes.md'],
  ['run.sh:7', 'run.sh'],
  ['app.py:10', 'app.py'],
  ['index.ts:5', 'index.ts'],
  ['Makefile:12', 'Makefile'],
  ['main.rs:42', 'main.rs'],
  ['config.prod.yaml:3', 'config.prod.yaml'],
  ['./a.b.c:3', './a.b.c'],
  ['~/x.y:1', '~/x.y'],
  ['Makefile.local:12', 'Makefile.local'],
  ['jail.local:12', 'jail.local'],
  ['rc.local:7', 'rc.local'],
  ['webpack.config.dev:7', 'webpack.config.dev'],
  ['service.svc:20', 'service.svc'],
  ['circuit.net:12', 'circuit.net'],
  ['input.com:7', 'input.com'],
  ['./printer.local:631', './printer.local'],
])('still links inline code %s whose extension may be a domain', async (text, path) => {
  vi.mocked(invoke).mockResolvedValue({ path: `/repo/${path}`, kind: 'file' });
  const chip = await render(`See \`${text}\`.`);
  expect(chip.textContent).toBe(text);
  await act(async () => chip.click());
  expect(
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'classify_path'),
  ).toEqual([['classify_path', { path, cwd: '/repo' }]]);
  expect(openDocument).toHaveBeenCalledExactlyOnceWith(text);
});

it.each([
  ['foo/bar.rs', 'foo/bar.rs'],
  ['src/main.rs:42', 'src/main.rs'],
  ['~/notes/todo.md', '~/notes/todo.md'],
  ['/etc/hosts', '/etc/hosts'],
])('still links inline code %s as a path', async (text, path) => {
  vi.mocked(invoke).mockResolvedValue({ path: `/repo/${path}`, kind: 'file' });
  const chip = await render(`See \`${text}\`.`);
  expect(chip.textContent).toBe(text);
  await act(async () => chip.click());
  expect(
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'classify_path'),
  ).toEqual([['classify_path', { path, cwd: '/repo' }]]);
  expect(openDocument).toHaveBeenCalledExactlyOnceWith(text);
});

it('links bare filenames in inline code only when uniquely matched in the workspace index', async () => {
  setWorkspaceFilesForTest('/repo', null, [
    'README.md',
    'apps/desktop/src/Markdown.tsx',
    'a/index.ts',
    'b/index.ts',
  ]);
  vi.mocked(invoke).mockResolvedValue({
    path: '/repo/apps/desktop/src/Markdown.tsx',
    kind: 'file',
  });
  const chip = await render('Check `Markdown.tsx` and `process.env` and `index.ts` and `1.2.3`.');
  expect(chip.textContent).toBe('Markdown.tsx');
  expect(chip.getAttribute('href')).toBe('apps/desktop/src/Markdown.tsx');
  expect(container.querySelectorAll('a.file-reference')).toHaveLength(1);
  await act(async () => chip.click());
  expect(openDocument).toHaveBeenCalledExactlyOnceWith('apps/desktop/src/Markdown.tsx');
});
