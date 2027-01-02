// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushDrafts } from '../src/composerDrafts';
import { clearDebugErrors, debugErrors } from '../src/report';
import { POLL_MS } from '../src/restartSequence';
import { StatusBar } from '../src/StatusBar';
import { defaultConfig, type Thread } from '../src/types';
import { UpdateDialog, useUpdates, type Updates } from '../src/UpdateControls';
import { FAILURE_DISMISSED } from '../src/updateFailure';
import type { UpdateStatus } from '../src/updateInstall';

const handlers = new Map<string, (event: { payload: unknown }) => void>();
vi.mock('../src/composerDrafts', () => ({ flushDrafts: vi.fn() }));
vi.mock('../src/api', () => ({ workflow: vi.fn(), backend: vi.fn(() => new Promise(() => {})) }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(name, handler);
    return () => handlers.delete(name);
  }),
}));

const current: UpdateStatus = {
  currentBuildId: '261102-aaaaaaaa',
  installedChannel: 'main',
  channel: 'main',
  development: false,
  available: null,
  phase: 'idle',
  received: 0,
  total: null,
  error: null,
};
const staged = (buildId: string): UpdateStatus => ({
  ...current,
  available: { buildId, channel: 'main', notes: null },
  phase: 'ready',
});

type Answer<T> = T | Error | Promise<T>;
let root: Root;
let container: HTMLDivElement;
let status: UpdateStatus;
/** What `restart_drain`, `restart_turns`, `install_update`, `check_update`, and `set_update_channel` answer next. */
let drains: Answer<number>[];
let counts: Answer<number>[];
let installs: Answer<null>[];
let checks: Answer<UpdateStatus>[];
let channelSaves: Answer<UpdateStatus>[];

let updates: Updates;

/** A thread the status bar shows, for its thread layout. */
const thread = {
  id: 'thread-1',
  title: 'Fix the build',
  cwd: '/home/sam/project',
  model: 'openai/gpt-5.5',
  status: 'idle',
  placement: 'active',
} as Thread;

/** A build whose arrival also mounts a field that takes focus, in the same commit. */
let intruder = '';

function Harness({ selected }: { selected?: Thread }) {
  updates = useUpdates();
  return (
    <>
      {!!intruder && updates.status?.available?.buildId === intruder && (
        // The test's focus thief.
        <input autoFocus aria-label="Elsewhere" />
      )}
      <StatusBar
        attach={{ state: 'local' }}
        refreshAll={vi.fn()}
        openHosts={vi.fn()}
        thread={selected}
        threads={selected ? [selected] : []}
        config={defaultConfig}
        home="/home"
        fail={vi.fn()}
        openEndpoints={vi.fn()}
        updates={updates}
      />
      {updates.open && <UpdateDialog updates={updates} />}
    </>
  );
}

async function render(selected?: Thread) {
  await act(async () => root.render(<Harness selected={selected} />));
}

/** Lets every reply and timer that is due run. */
const settle = () => act(() => new Promise((resolve) => setTimeout(resolve)));
/** The status bar's update control. */
const control = () => container.querySelector('.status-bar .status-update');
/**
 * What the control says: its button or its step, without the buttons beside
 * it, in a wide bar's words (a narrow bar's are `.update-short`).
 */
const text = () => {
  const label = control()?.querySelector(
    '.update-available, .update-step, .update-error, .update-failed',
  );
  if (!label) return undefined;
  const words = label.cloneNode(true) as Element;
  for (const short of words.querySelectorAll('.update-short')) short.remove();
  return words.textContent;
};
/** The words a narrow bar shows for the step in their place. */
const short = () => control()?.querySelector('.update-short')?.textContent;
const state = () => control()?.getAttribute('data-state');
const alert = () => control()?.querySelector('[role="alert"]')?.textContent;
const dialog = () => container.querySelector('.update-dialog');
const channelButton = () =>
  container.querySelector<HTMLButtonElement>('.status-bar [aria-label="Update channel"]')!;
const button = (label: string, within: Element | null = control()) =>
  [...(within?.querySelectorAll('button') ?? [])].find(
    (each) => each.textContent === label || each.getAttribute('aria-label') === label,
  );
const click = async (label: string, within?: Element | null) => {
  await act(async () => button(label, within)!.click());
  await settle();
};
const calls = (name: string) =>
  vi.mocked(invoke).mock.calls.filter(([command]) => command === name);
/** The ids `release_restart` was asked to let go of, after the one at load. */
const released = () => calls('release_restart').map(([, args]) => (args as { id: number }).id);
const publish = async (next: UpdateStatus) => {
  await act(async () => handlers.get('river-pilot-update')!({ payload: next }));
  await settle();
};
const answer = async <T,>(queue: Answer<T>[], fallback: T) => {
  const next = queue.length ? queue.shift()! : fallback;
  if (next instanceof Error) throw next;
  return next;
};
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}
/** The id of the sequence that drained last. */
const sequenceId = () => (calls('restart_drain').at(-1)![1] as { id: number }).id;

/**
 * The window's own modal dialog: opening keeps where focus was and moves
 * focus in; closing returns it there.
 */
function returningDialogs() {
  const opener = new WeakMap<HTMLDialogElement, Element | null>();
  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    opener.set(this, document.activeElement);
    this.querySelector<HTMLElement>('button:not(:disabled), select:not(:disabled)')?.focus();
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    const element = opener.get(this);
    opener.delete(this);
    if (element instanceof HTMLElement && element.isConnected) element.focus();
  };
}

const BUILD = { buildId: '261103-bbbbbbbb', channel: 'main' };
const BUILDS = '261102-aaaaaaaa → 261103-bbbbbbbb · Main channel';

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  status = staged('261103-bbbbbbbb');
  drains = [];
  counts = [];
  installs = [];
  checks = [];
  channelSaves = [];
  clearDebugErrors();
  // The window's own storage, as the other tests stub it: Node's built-in
  // localStorage, which newer Node puts on the global, holds nothing here.
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
  });
  vi.mocked(flushDrafts).mockReset().mockResolvedValue(undefined);
  vi.mocked(invoke)
    .mockReset()
    .mockImplementation(async (command: string) => {
      if (command === 'update_status') return status;
      if (command === 'restart_drain') return answer(drains, 0);
      if (command === 'restart_turns') return answer(counts, 0);
      if (command === 'install_update') return answer(installs, null);
      if (command === 'check_update') return answer(checks, status);
      if (command === 'set_update_channel') return answer(channelSaves, status);
      if (command === 'release_restart') return null;
      throw new Error(`unexpected ${command}`);
    });
  await render();
  // A window that loads lets go of any drain an earlier page held.
  expect(calls('release_restart')).toEqual([['release_restart', { id: null }]]);
  vi.mocked(invoke).mockClear();
});

afterEach(async () => {
  intruder = '';
  vi.useRealTimers();
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  handlers.clear();
});

it('offers a staged build at once as Update client, beside the channel, and restarts nothing until clicked', async () => {
  expect(text()).toBe('Update client');
  expect(state()).toBe('ready');
  expect(control()?.getAttribute('role')).toBe('status');
  expect(control()?.parentElement?.className).toBe('status-updates');
  // The channel badge is a widget of its own, right after the update control's box.
  expect(control()?.parentElement?.nextElementSibling).toBe(channelButton());
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  expect(indicator.querySelector('svg')).not.toBeNull();
  expect(indicator.title).toBe(BUILDS);
  // The one update control: no other restart button anywhere in the window.
  expect(container.querySelector('.update-ready')).toBeNull();
  expect(button('Restart', container)).toBeUndefined();
  await settle();
  expect(calls('restart_drain')).toEqual([]);
});

it('says in the tooltip when the update was staged', async () => {
  const stagedAt = 1_793_900_000;
  const next = staged('261103-bbbbbbbb');
  await publish({ ...next, available: { ...next.available!, stagedAt } });
  expect(control()!.querySelector<HTMLButtonElement>('.update-available')!.title).toBe(
    `${BUILDS} · staged ${new Date(stagedAt * 1000).toLocaleString()}`,
  );
});

it('says Go back when the staged build is a go-back the user confirmed', async () => {
  const back = staged('261020-cccccccc');
  await publish({ ...back, available: { ...back.available!, back: true } });
  expect(text()).toBe('Go back');
  await settle();
  expect(calls('restart_drain')).toEqual([]);
});

it('shows nothing while the client is current or a development build', async () => {
  await publish(current);
  expect(state()).toBe('none');
  expect(control()?.querySelector('button')).toBeNull();
  await publish({ ...staged('261103-bbbbbbbb'), development: true });
  expect(state()).toBe('none');
  expect(control()?.querySelector('button')).toBeNull();
});

it('appears when a build the hourly heal staged reaches the window', async () => {
  await publish(current);
  // Its box in the bar says it is empty, from the control's own state: the stylesheet takes it
  // out of the bar's row by that, not by a selector over the control's children.
  expect(control()?.parentElement?.hasAttribute('data-empty')).toBe(true);
  await publish(staged('261104-cccccccc'));
  expect(text()).toBe('Update client');
  expect(control()?.parentElement?.hasAttribute('data-empty')).toBe(false);
  expect(control()!.querySelector<HTMLButtonElement>('.update-available')!.title).toContain(
    '261104-cccccccc',
  );
});

it('stays after the update dialog, opened from the channel button, closes', async () => {
  await act(async () => channelButton().click());
  expect(dialog()).not.toBeNull();
  await act(async () => updates.dismiss());
  expect(dialog()).toBeNull();
  expect(text()).toBe('Update client');
});

it('hides once a check finds no update', async () => {
  checks = [current];
  await act(async () => updates.check());
  expect(state()).toBe('none');
});

it('drains, then saves under the modal dialog, then restarts under the drain', async () => {
  let openWhileSaving: boolean | undefined;
  vi.mocked(flushDrafts).mockImplementation(async () => {
    openWhileSaving = !!dialog();
  });
  await click('Update client');
  const id = sequenceId();
  expect(calls('restart_drain')).toEqual([['restart_drain', { id, ...BUILD }]]);
  expect(openWhileSaving).toBe(true);
  expect(flushDrafts).toHaveBeenCalledOnce();
  expect(calls('install_update')).toEqual([['install_update', { ...BUILD, sequence: id }]]);
  expect(released()).toEqual([]);
  expect(text()).toBe('Restarting…');
  expect(state()).toBe('restarting');
});

it('waits under the drain for the turns already running, then restarts', async () => {
  drains = [2];
  counts = [1, 0];
  vi.useFakeTimers();
  await act(async () => button('Update client')!.click());
  expect(text()).toBe('Restarts when 2 turns finish');
  expect(short()).toBe('2 turns left');
  expect(state()).toBe('waiting');
  expect(control()!.querySelector('.update-step')?.getAttribute('title')).toBe(
    `New turns wait until River Pilot restarts · ${BUILDS}`,
  );
  expect(button('Cancel restart')).toBeDefined();
  expect(calls('restart_turns')).toEqual([]);
  await act(async () => vi.advanceTimersByTime(POLL_MS));
  expect(calls('restart_turns')).toEqual([['restart_turns', { id: sequenceId() }]]);
  expect(text()).toBe('Restarts when 1 turn finishes');
  expect(short()).toBe('1 turn left');
  expect(flushDrafts).not.toHaveBeenCalled();
  expect(calls('install_update')).toEqual([]);
  await act(async () => vi.advanceTimersByTime(POLL_MS));
  expect(flushDrafts).toHaveBeenCalledOnce();
  expect(calls('install_update')).toHaveLength(1);
});

it('hands keyboard focus from Update client to Cancel, and back once cancelled', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  expect(text()).toBe('Restarts when 2 turns finish');
  expect(document.activeElement).toBe(button('Cancel restart'));
  await act(async () => button('Cancel restart')!.click());
  expect(text()).toBe('Update client');
  expect(document.activeElement).toBe(button('Update client'));
});

it('hands focus to Update client when a newer build ends the restart Cancel belonged to', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  expect(document.activeElement).toBe(button('Cancel restart'));
  await act(async () =>
    handlers.get('river-pilot-update')!({ payload: staged('261104-cccccccc') }),
  );
  await act(async () => vi.advanceTimersByTime(POLL_MS));
  expect(text()).toBe('Update client');
  expect(button('Update client')?.disabled).toBe(false);
  expect(document.activeElement).toBe(button('Update client'));
});

it('keeps the control, and its focus, when the bar switches to and from a thread', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  const before = control();
  await render(thread);
  expect(container.querySelector('.status-bar .backend')).not.toBeNull();
  expect(control()).toBe(before);
  expect(document.activeElement).toBe(button('Cancel restart'));
  await render();
  expect(control()).toBe(before);
  expect(text()).toBe('Restarts when 2 turns finish');
});

it('leaves focus where the user put it while a restart waits', async () => {
  drains = [2];
  vi.useFakeTimers();
  const elsewhere = document.createElement('input');
  container.append(elsewhere);
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  // Focus leaves before the drain answers.
  await act(async () => {
    indicator.click();
    elsewhere.focus();
  });
  expect(text()).toBe('Restarts when 2 turns finish');
  expect(document.activeElement).toBe(elsewhere);
});

it('leaves focus on the body, where the user moved it, when a later status arrives', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  await act(async () => button('Cancel restart')!.click());
  expect(document.activeElement).toBe(button('Update client'));
  // The user clicks empty space: focus goes to the body.
  await act(async () => button('Update client')!.blur());
  expect(document.activeElement).toBe(document.body);
  await act(async () =>
    handlers.get('river-pilot-update')!({ payload: staged('261103-bbbbbbbb') }),
  );
  expect(text()).toBe('Update client');
  expect(document.activeElement).toBe(document.body);
});

it('takes no focus for an update that arrives after the control had nothing to show', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  await act(async () => button('Cancel restart')!.click());
  expect(document.activeElement).toBe(button('Update client'));
  // A check finds the update gone: the control empties, and its focus with it.
  await act(async () => handlers.get('river-pilot-update')!({ payload: current }));
  expect(state()).toBe('none');
  expect(document.activeElement).toBe(document.body);
  await act(async () =>
    handlers.get('river-pilot-update')!({ payload: staged('261104-cccccccc') }),
  );
  expect(text()).toBe('Update client');
  expect(document.activeElement).toBe(document.body);
});

it('lets go of focus that comes to the control after it emptied, when a button appears', async () => {
  await publish(current);
  expect(state()).toBe('none');
  // Focus comes to the emptied control, as a dialog returning it there would.
  await act(async () => (control() as HTMLElement).focus());
  expect(document.activeElement).toBe(control());
  await publish(staged('261104-cccccccc'));
  expect(text()).toBe('Update client');
  expect(document.activeElement).toBe(document.body);
});

it('returns focus to the channel badge when the update dialog it opened closes', async () => {
  returningDialogs();
  channelButton().focus();
  await act(async () => channelButton().click());
  expect(dialog()!.contains(document.activeElement)).toBe(true);
  await act(async () => updates.dismiss());
  expect(dialog()).toBeNull();
  expect(document.activeElement).toBe(channelButton());
});

it('ends the handoff when the control empties while the update dialog holds focus', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  await act(async () => button('Cancel restart')!.click());
  expect(document.activeElement).toBe(button('Update client'));
  // The update dialog opens and takes focus, as showModal does in the window.
  await act(async () => channelButton().click());
  await act(async () => dialog()!.querySelector<HTMLButtonElement>('button')!.focus());
  expect(dialog()!.contains(document.activeElement)).toBe(true);
  await act(async () => handlers.get('river-pilot-update')!({ payload: current }));
  expect(state()).toBe('none');
  await act(async () =>
    handlers.get('river-pilot-update')!({ payload: staged('261104-cccccccc') }),
  );
  await act(async () => updates.dismiss());
  expect(dialog()).toBeNull();
  expect(text()).toBe('Update client');
  expect(document.activeElement).toBe(document.body);
});

it('ends the handoff when focus leaves for the body, though the next status takes what held it', async () => {
  drains = [2];
  vi.useFakeTimers();
  const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
  indicator.focus();
  await act(async () => indicator.click());
  expect(document.activeElement).toBe(button('Cancel restart'));
  // Focus leaves for the body, and a newer build ends the restart before
  // the control renders again: the Cancel that held focus goes with it.
  await act(async () => {
    button('Cancel restart')!.blur();
    handlers.get('river-pilot-update')!({ payload: staged('261104-cccccccc') });
  });
  await act(async () => vi.advanceTimersByTime(POLL_MS));
  expect(text()).toBe('Update client');
  expect(button('Update client')?.disabled).toBe(false);
  expect(document.activeElement).toBe(document.body);
});

describe('draining', () => {
  it('Cancel lets go of the drain once it is held, and restarts nothing', async () => {
    const drain = deferred<number>();
    drains = [drain.promise];
    await click('Update client');
    expect(text()).toBe('Getting ready to restart…');
    expect(short()).toBe('Getting ready…');
    expect(state()).toBe('draining');
    await click('Cancel restart');
    expect(text()).toBe('Update client');
    await act(async () => drain.resolve(0));
    await settle();
    expect(released()).toContain(sequenceId());
    expect(calls('restart_turns')).toEqual([]);
    expect(calls('install_update')).toEqual([]);
    expect(dialog()).toBeNull();
  });

  it('closing the update dialog, opened meanwhile from the channel button, is Cancel', async () => {
    const drain = deferred<number>();
    drains = [drain.promise];
    await click('Update client');
    await act(async () => channelButton().click());
    await act(async () => {
      dialog()!.dispatchEvent(new Event('cancel', { cancelable: true }));
    });
    expect(dialog()).toBeNull();
    expect(text()).toBe('Update client');
    await act(async () => drain.resolve(0));
    await settle();
    expect(released()).toContain(sequenceId());
    expect(calls('install_update')).toEqual([]);
  });

  it('a late reply from a cancelled sequence moves nothing', async () => {
    const first = deferred<number>();
    const second = deferred<number>();
    drains = [first.promise, second.promise];
    await click('Update client');
    const old = sequenceId();
    await click('Cancel restart');
    await click('Update client');
    const live = sequenceId();
    expect(live).not.toBe(old);
    await act(async () => first.resolve(0));
    await settle();
    expect(released()).toContain(old);
    expect(text()).toBe('Getting ready to restart…');
    expect(calls('install_update')).toEqual([]);
    await act(async () => second.resolve(0));
    await settle();
    expect(calls('install_update')).toEqual([['install_update', { ...BUILD, sequence: live }]]);
  });

  it('a failure returns to idle with the error, and never applies', async () => {
    drains = [new Error('river-pilot-daemon cannot hold new turns for a restart')];
    await click('Update client');
    expect(state()).toBe('restart-failed');
    expect(alert()).toBe('Restart failed: river-pilot-daemon cannot hold new turns for a restart');
    expect(control()!.querySelector('.update-error')?.getAttribute('title')).toBe(
      'river-pilot-daemon cannot hold new turns for a restart',
    );
    expect(released()).toContain(sequenceId());
    expect(calls('install_update')).toEqual([]);
    expect(dialog()).toBeNull();
  });

  it('hands keyboard focus to Retry when draining fails, and back to Cancel restart on Retry', async () => {
    const firstDrain = deferred<number>();
    const retryDrain = deferred<number>();
    drains = [firstDrain.promise, retryDrain.promise];
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    expect(state()).toBe('draining');
    expect(document.activeElement).toBe(button('Cancel restart'));
    await act(async () => firstDrain.reject(new Error('disabled in test')));
    await settle();
    expect(state()).toBe('restart-failed');
    expect(document.activeElement).toBe(button('Retry'));
    // Retrying from keyboard must hand focus to Cancel restart, never Restart now.
    await act(async () => button('Retry')!.click());
    expect(state()).toBe('draining');
    expect(document.activeElement).toBe(button('Cancel restart'));
    await act(async () => button('Cancel restart')!.click());
    expect(document.activeElement).toBe(button('Update client'));
  });

  it('Restart now enters saving, awaits the drain, and applies with interrupt while holding the drain', async () => {
    const drain = deferred<number>();
    const saved = deferred<void>();
    drains = [drain.promise];
    vi.mocked(flushDrafts).mockReturnValueOnce(saved.promise);
    await click('Update client');
    const id = sequenceId();
    expect(state()).toBe('draining');
    expect(button('Restart now')).toBeDefined();
    await click('Restart now');
    expect(state()).toBe('restarting');
    expect(text()).toBe('Saving work…');
    expect(dialog()?.textContent).toContain('Saving work');
    await act(async () => saved.resolve());
    await settle();
    // Still waiting for `restart_drain` so `install_update` takes the held drain.
    expect(calls('install_update')).toEqual([]);
    await act(async () => drain.resolve(3));
    await settle();
    expect(calls('restart_turns')).toEqual([]);
    expect(released()).toEqual([]);
    expect(calls('install_update')).toEqual([
      ['install_update', { ...BUILD, sequence: id, interrupt: true }],
    ]);
    expect(text()).toBe('Restarting…');
  });

  it('Cancel during saving after Restart now in draining still releases the drain once it arrives', async () => {
    const drain = deferred<number>();
    const saved = deferred<void>();
    drains = [drain.promise];
    vi.mocked(flushDrafts).mockReturnValueOnce(saved.promise);
    await click('Update client');
    const id = sequenceId();
    await click('Restart now');
    await click('Cancel restart', dialog());
    expect(text()).toBe('Update client');
    vi.mocked(invoke).mockClear();
    await act(async () => {
      saved.resolve();
      drain.resolve(2);
    });
    await settle();
    expect(released()).toEqual([id]);
    expect(calls('install_update')).toEqual([]);
  });
});

describe('waiting', () => {
  beforeEach(() => {
    drains = [2];
  });

  it('Cancel lets go of the drain, and no count or restart follows', async () => {
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    await act(async () => button('Cancel restart')!.click());
    expect(released()).toEqual([sequenceId()]);
    expect(text()).toBe('Update client');
    await act(async () => vi.advanceTimersByTime(POLL_MS * 3));
    expect(calls('restart_turns')).toEqual([]);
    expect(calls('install_update')).toEqual([]);
  });

  it('closing the update dialog, opened meanwhile, is Cancel', async () => {
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    await act(async () => channelButton().click());
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(dialog()).toBeNull();
    expect(released()).toEqual([sequenceId()]);
    await act(async () => vi.advanceTimersByTime(POLL_MS * 3));
    expect(calls('restart_turns')).toEqual([]);
    expect(calls('install_update')).toEqual([]);
  });

  it('is the only owner: the dialog can neither restart, check nor switch channels meanwhile', async () => {
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    await act(async () => channelButton().click());
    expect(button('Restart', dialog())?.disabled).toBe(true);
    expect(button('Check for updates', dialog())?.disabled).toBe(true);
    expect(dialog()!.querySelector('select')?.disabled).toBe(true);
    await act(async () => updates.install());
    expect(flushDrafts).not.toHaveBeenCalled();
    expect(calls('install_update')).toEqual([]);
    expect(text()).toBe('Restarts when 2 turns finish');
  });

  it('a count that comes back after Cancel moves nothing', async () => {
    const count = deferred<number>();
    counts = [count.promise];
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    await act(async () => vi.advanceTimersByTime(POLL_MS));
    expect(calls('restart_turns')).toHaveLength(1);
    await act(async () => button('Cancel restart')!.click());
    await act(async () => count.resolve(0));
    expect(flushDrafts).not.toHaveBeenCalled();
    expect(calls('install_update')).toEqual([]);
    expect(text()).toBe('Update client');
  });

  it('a failed count returns to idle with the error, and never applies', async () => {
    counts = [new Error('river-pilot-daemon stopped holding new turns; restart again')];
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    await act(async () => vi.advanceTimersByTime(POLL_MS));
    expect(alert()).toBe(
      'Restart failed: river-pilot-daemon stopped holding new turns; restart again',
    );
    expect(released()).toEqual([sequenceId()]);
    expect(flushDrafts).not.toHaveBeenCalled();
    expect(calls('install_update')).toEqual([]);
  });

  it('hands keyboard focus from Cancel restart to Retry when a turn poll fails', async () => {
    counts = [new Error('river-pilot-daemon stopped holding new turns; restart again')];
    vi.useFakeTimers();
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    expect(state()).toBe('waiting');
    expect(document.activeElement).toBe(button('Cancel restart'));
    await act(async () => vi.advanceTimersByTime(POLL_MS));
    expect(state()).toBe('restart-failed');
    expect(document.activeElement).toBe(button('Retry'));
  });

  it('a newer staged build leaves the wait; it needs its own click', async () => {
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    await act(async () =>
      handlers.get('river-pilot-update')!({ payload: staged('261104-cccccccc') }),
    );
    await act(async () => vi.advanceTimersByTime(POLL_MS * 3));
    expect(released()).toEqual([sequenceId()]);
    expect(text()).toBe('Update client');
    expect(control()!.querySelector<HTMLButtonElement>('.update-available')!.title).toContain(
      '261104-cccccccc',
    );
    expect(calls('install_update')).toEqual([]);
  });

  it('Restart now skips waiting → saving → applying, interrupts turns, and keeps the drain held', async () => {
    const saved = deferred<void>();
    const applied = deferred<null>();
    vi.mocked(flushDrafts).mockReturnValueOnce(saved.promise);
    installs = [applied.promise];
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    const id = sequenceId();
    expect(state()).toBe('waiting');
    expect(button('Restart now')).toBeDefined();

    await act(async () => button('Restart now')!.click());
    expect(state()).toBe('restarting');
    expect(text()).toBe('Saving work…');
    expect(dialog()?.textContent).toContain('Saving work');
    expect(flushDrafts).toHaveBeenCalledOnce();
    expect(calls('install_update')).toEqual([]);
    expect(released()).toEqual([]);

    // Poll timer was cleared when skipping the wait.
    await act(async () => vi.advanceTimersByTime(POLL_MS * 3));
    expect(calls('restart_turns')).toEqual([]);

    await act(async () => saved.resolve());
    expect(text()).toBe('Restarting…');
    expect(released()).toEqual([]);
    expect(calls('install_update')).toEqual([
      ['install_update', { ...BUILD, sequence: id, interrupt: true }],
    ]);
  });

  it('ignores a late poll reply or error after Restart now skips the wait', async () => {
    const poll = deferred<number>();
    const saved = deferred<void>();
    const applied = deferred<null>();
    counts = [poll.promise];
    installs = [applied.promise];
    vi.mocked(flushDrafts).mockReturnValueOnce(saved.promise);
    vi.useFakeTimers();

    await act(async () => button('Update client')!.click());
    const id = sequenceId();
    await act(async () => vi.advanceTimersByTime(POLL_MS));
    expect(calls('restart_turns')).toEqual([['restart_turns', { id }]]);

    // User clicks Restart now while `restart_turns` is still in flight.
    await act(async () => button('Restart now')!.click());
    expect(text()).toBe('Saving work…');

    // Late poll reply reporting 2 turns still running does not pull the sequence back to waiting.
    await act(async () => poll.resolve(2));
    expect(state()).toBe('restarting');
    expect(text()).toBe('Saving work…');
    await act(async () => vi.advanceTimersByTime(POLL_MS * 2));
    expect(calls('restart_turns')).toHaveLength(1);

    await act(async () => saved.resolve());
    expect(text()).toBe('Restarting…');
    expect(flushDrafts).toHaveBeenCalledOnce();
    expect(calls('install_update')).toEqual([
      ['install_update', { ...BUILD, sequence: id, interrupt: true }],
    ]);
    expect(released()).toEqual([]);
  });

  it('waits out an in-flight poll before applying on Restart now, ignoring 0-turn replies and failing closed if the poll lost the drain', async () => {
    // 1. Drafts finish saving while `restart_turns` is still in flight: `applying` waits for the
    //    poll to settle so `install_update` never races `restart_turns` on the host's held drain,
    //    and a 0-turn reply does not double-save or double-install.
    const zeroPoll = deferred<number>();
    const saved = deferred<void>();
    const applied = deferred<null>();
    drains = [2];
    counts = [zeroPoll.promise];
    installs = [applied.promise];
    vi.mocked(flushDrafts).mockReset().mockReturnValueOnce(saved.promise);
    vi.useFakeTimers();

    await act(async () => button('Update client')!.click());
    const id = sequenceId();
    await act(async () => vi.advanceTimersByTime(POLL_MS));
    await act(async () => button('Restart now')!.click());
    await act(async () => saved.resolve());
    // Still in `saving` until the in-flight `restart_turns` settles.
    expect(text()).toBe('Saving work…');
    expect(calls('install_update')).toEqual([]);

    await act(async () => zeroPoll.resolve(0));
    expect(flushDrafts).toHaveBeenCalledOnce();
    expect(text()).toBe('Restarting…');
    expect(calls('install_update')).toEqual([
      ['install_update', { ...BUILD, sequence: id, interrupt: true }],
    ]);

    await act(async () => applied.reject(new Error('reset')));
    await act(async () => button('Dismiss restart failure')!.click());
    vi.mocked(invoke).mockClear();

    // 2. Even after drafts finish saving, if the in-flight `restart_turns` rejects (meaning the
    //    host dropped its drain), `saving` aborts before `install_update` is ever called.
    const failedPoll = deferred<number>();
    const fastSave = deferred<void>();
    drains = [2];
    counts = [failedPoll.promise];
    vi.mocked(flushDrafts).mockReset().mockReturnValueOnce(fastSave.promise);

    await act(async () => button('Update client')!.click());
    const failedId = sequenceId();
    await act(async () => vi.advanceTimersByTime(POLL_MS));
    await act(async () => button('Restart now')!.click());
    await act(async () => fastSave.resolve());
    expect(text()).toBe('Saving work…');
    expect(calls('install_update')).toEqual([]);

    await act(async () =>
      failedPoll.reject(new Error('river-pilot-daemon stopped holding new turns')),
    );
    expect(dialog()).toBeNull();
    expect(state()).toBe('restart-failed');
    expect(alert()).toBe('Restart failed: river-pilot-daemon stopped holding new turns');
    expect(released()).toEqual([failedId]);
    expect(calls('install_update')).toEqual([]);
  });

  it('hands keyboard focus from Restart now through saving to Retry when applying fails', async () => {
    const applied = deferred<null>();
    installs = [applied.promise];
    vi.useFakeTimers();
    await act(async () => button('Update client')!.click());
    const restartNow = button('Restart now')!;
    restartNow.focus();
    await act(async () => restartNow.click());
    expect(text()).toBe('Restarting…');
    expect(document.activeElement).toBe(control());
    await act(async () => applied.reject(new Error('apply failed')));
    expect(document.activeElement).toBe(button('Retry'));
  });
});

describe('saving', () => {
  let saved: ReturnType<typeof deferred<void>>;
  beforeEach(() => {
    saved = deferred<void>();
    vi.mocked(flushDrafts).mockReturnValueOnce(saved.promise);
  });

  it('the dialog is up, and its Cancel lets go of the drain, keeps the drafts and restarts nothing', async () => {
    await click('Update client');
    expect(dialog()?.textContent).toContain('Saving work');
    expect(text()).toBe('Saving work…');
    expect(state()).toBe('restarting');
    // The modal dialog holds the only Cancel now.
    expect(button('Cancel restart')).toBeUndefined();
    await click('Cancel restart', dialog());
    expect(dialog()).toBeNull();
    expect(released()).toEqual([sequenceId()]);
    expect(text()).toBe('Update client');
    await act(async () => saved.resolve());
    await settle();
    expect(calls('install_update')).toEqual([]);
  });

  it('keeps the focus handoff through the saving dialog, and hands focus to Retry when saving fails', async () => {
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    expect(dialog()?.textContent).toContain('Saving work');
    // The modal dialog takes focus, as showModal does in the window.
    button('Cancel restart', dialog())!.focus();
    // Another render while saving: the host's download progress, say.
    await act(async () =>
      handlers.get('river-pilot-update-progress')!({ payload: { received: 1, total: 2 } }),
    );
    expect(document.activeElement).toBe(button('Cancel restart', dialog()));
    await act(async () => saved.reject(new Error('A file edit exists only in memory')));
    await settle();
    expect(dialog()).toBeNull();
    expect(document.activeElement).toBe(button('Retry'));
  });

  it('lets go of focus the closing dialog returns to the control once the update it saved for has gone', async () => {
    returningDialogs();
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    expect(dialog()?.textContent).toContain('Saving work');
    expect(dialog()!.contains(document.activeElement)).toBe(true);
    // The staged build goes while the dialog saves: the restart ends, and
    // the dialog closes, returning focus to the control it opened from.
    await publish(current);
    expect(dialog()).toBeNull();
    expect(state()).toBe('none');
    expect(document.activeElement).toBe(document.body);
    await publish(staged('261104-cccccccc'));
    expect(text()).toBe('Update client');
    expect(document.activeElement).toBe(document.body);
  });

  it('closing the dialog is Cancel', async () => {
    await click('Update client');
    await act(async () => {
      dialog()!.dispatchEvent(new Event('cancel', { cancelable: true }));
    });
    expect(dialog()).toBeNull();
    expect(released()).toEqual([sequenceId()]);
    await act(async () => saved.resolve());
    await settle();
    expect(calls('install_update')).toEqual([]);
  });

  it('a save that finishes after Cancel moves nothing, and the next sequence restarts once', async () => {
    await click('Update client');
    const old = sequenceId();
    await click('Cancel restart', dialog());
    await click('Update client');
    const live = sequenceId();
    await act(async () => saved.resolve());
    await settle();
    expect(calls('install_update')).toEqual([['install_update', { ...BUILD, sequence: live }]]);
    expect(released()).toEqual([old]);
  });

  it('a failed save returns to idle with the error, and never applies', async () => {
    await click('Update client');
    await act(async () => saved.reject(new Error('A file edit exists only in memory')));
    await settle();
    expect(alert()).toBe('Restart failed: A file edit exists only in memory');
    expect(dialog()).toBeNull();
    expect(released()).toEqual([sequenceId()]);
    expect(calls('install_update')).toEqual([]);
  });

  it('a window that unmounts while saving leaves the sequence', async () => {
    await click('Update client');
    await act(async () => root.unmount());
    root = createRoot(container);
    expect(released()).toEqual([sequenceId()]);
    await act(async () => saved.resolve());
    await settle();
    expect(calls('install_update')).toEqual([]);
  });
});

describe('applying', () => {
  let applied: ReturnType<typeof deferred<null>>;
  beforeEach(() => {
    applied = deferred<null>();
    installs = [applied.promise];
  });

  it('offers no Cancel: the control has none and the dialog cannot be closed', async () => {
    await click('Update client');
    expect(text()).toBe('Restarting…');
    expect(control()?.querySelector('button')).toBeNull();
    expect(button('Close', dialog())?.disabled).toBe(true);
    await act(async () => button('Close', dialog())!.click());
    expect(dialog()).not.toBeNull();
    expect(released()).toEqual([]);
  });

  it('closing the dialog does nothing', async () => {
    await click('Update client');
    for (const close of [
      () => dialog()!.dispatchEvent(new Event('cancel', { cancelable: true })),
      () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
    ])
      await act(async () => {
        close();
      });
    expect(dialog()?.textContent).toContain('Restarting');
    expect(released()).toEqual([]);
  });

  it('a late reply from a cancelled sequence moves nothing', async () => {
    const stale = deferred<number>();
    drains = [stale.promise];
    await click('Update client');
    const old = sequenceId();
    await click('Cancel restart');
    await click('Update client');
    expect(calls('install_update')).toHaveLength(1);
    await act(async () => stale.resolve(0));
    await settle();
    expect(released()).toContain(old);
    expect(calls('install_update')).toHaveLength(1);
    expect(dialog()?.textContent).toContain('Restarting');
  });

  it('a failure says Restart failed, with the error, Retry and Dismiss', async () => {
    await click('Update client');
    await act(async () =>
      applied.reject(new Error('river-pilot-installer did not take over the restart within 150s')),
    );
    await settle();
    expect(dialog()).toBeNull();
    expect(state()).toBe('restart-failed');
    expect(alert()).toBe(
      'Restart failed: river-pilot-installer did not take over the restart within 150s',
    );
    expect(released()).toEqual([sequenceId()]);
    expect(button('Retry')?.title).toBe('Restart into 261103-bbbbbbbb again');
    await click('Retry');
    expect(calls('restart_drain')).toHaveLength(2);
    expect(calls('install_update')).toHaveLength(2);
  });

  it('Dismiss returns a failed restart to Update client', async () => {
    await click('Update client');
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    expect(alert()).toBe('Restart failed: apply failed');
    await click('Dismiss restart failure');
    expect(text()).toBe('Update client');
    expect(alert()).toBeUndefined();
  });

  it('hands keyboard focus to Retry when a restart started from the keyboard fails', async () => {
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    expect(document.activeElement).toBe(button('Retry'));
  });

  it('hands focus the closing dialog returns to the control on to Retry when the install fails', async () => {
    returningDialogs();
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    expect(text()).toBe('Restarting…');
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    expect(alert()).toBe('Restart failed: apply failed');
    expect(document.activeElement).toBe(button('Retry'));
  });

  it('leaves focus the user moves elsewhere while it restarts there when the restart fails', async () => {
    const elsewhere = document.createElement('input');
    container.append(elsewhere);
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    // Restarting has no button: the handoff waits for the next state's.
    expect(text()).toBe('Restarting…');
    expect(control()?.querySelector('button')).toBeNull();
    await act(async () => elsewhere.focus());
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    expect(alert()).toBe('Restart failed: apply failed');
    expect(document.activeElement).toBe(elsewhere);
  });

  it('holds focus on the control itself through Restarting, then hands it to Retry', async () => {
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    expect(text()).toBe('Restarting…');
    expect(document.activeElement).toBe(control());
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    expect(document.activeElement).toBe(button('Retry'));
  });

  it('leaves focus that something else takes in the same update where it went', async () => {
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    expect(document.activeElement).toBe(button('Retry'));
    // A newer build takes Retry away, and in the same commit a field
    // elsewhere takes focus: it is not the control's to take back.
    intruder = '261104-cccccccc';
    await publish(staged('261104-cccccccc'));
    expect(text()).toBe('Update client');
    expect(document.activeElement).toBe(container.querySelector('[aria-label="Elsewhere"]'));
  });

  it('takes no focus when the button a Tab was moving to goes before focus lands', async () => {
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    const retry = button('Retry')!;
    const dismiss = button('Dismiss restart failure')!;
    // As WebKit moves focus for a key: the focusout names Dismiss while
    // focus is on the body. A newer build then takes Dismiss, so no
    // focusin comes, and nothing held focus in the control as it went.
    const active = vi.spyOn(document, 'activeElement', 'get').mockReturnValue(document.body);
    await act(async () => {
      retry.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: dismiss }));
    });
    await publish(staged('261104-cccccccc'));
    active.mockRestore();
    expect(text()).toBe('Update client');
    expect(document.activeElement).toBe(document.body);
  });

  it('keeps the handoff when Tab and Shift+Tab move focus within the control', async () => {
    await act(async () => {
      const indicator = control()!.querySelector<HTMLButtonElement>('.update-available')!;
      indicator.focus();
      indicator.click();
    });
    await settle();
    await act(async () => applied.reject(new Error('apply failed')));
    await settle();
    const retry = button('Retry')!;
    const dismiss = button('Dismiss restart failure')!;
    expect(document.activeElement).toBe(retry);
    // As WebKit moves focus for a key: the focusout names where focus goes
    // while focus is on the body, the control renders before it lands (the
    // host's download progress, say), and the focusin comes last.
    const press = async (from: HTMLElement, to: HTMLElement) => {
      const active = vi.spyOn(document, 'activeElement', 'get').mockReturnValue(document.body);
      await act(async () => {
        from.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: to }));
      });
      await act(async () =>
        handlers.get('river-pilot-update-progress')!({ payload: { received: 1, total: 2 } }),
      );
      active.mockRestore();
      await act(async () => to.focus());
    };
    await press(retry, dismiss);
    await press(dismiss, retry);
    await press(retry, dismiss);
    expect(document.activeElement).toBe(dismiss);
    await publish(staged('261104-cccccccc'));
    expect(text()).toBe('Update client');
    expect(document.activeElement).toBe(button('Update client'));
  });
});

it("says the update dialog's own Restart, which interrupts turns, in the status bar too", async () => {
  await act(async () => channelButton().click());
  expect(dialog()?.textContent).toContain('interrupts active turns');
  const saved = deferred<void>();
  vi.mocked(flushDrafts).mockReturnValueOnce(saved.promise);
  await click('Restart', dialog());
  expect(text()).toBe('Saving work…');
  await act(async () => saved.resolve());
  await settle();
  expect(calls('restart_drain')).toEqual([]);
  expect(calls('install_update')).toEqual([['install_update', BUILD]]);
  expect(text()).toBe('Restarting…');
});

describe('a background failure', () => {
  const failed = { ...current, error: 'gh: offline', failed: 'check' as const };
  const checking = { ...current, phase: 'checking' as const };

  it('says Update failed, which opens the update dialog with the failure and its Retry', async () => {
    await publish(failed);
    expect(state()).toBe('failed');
    expect(text()).toBe('Update failed');
    expect(control()!.querySelector<HTMLButtonElement>('.update-failed')!.title).toBe(
      'Update check failed: gh: offline',
    );
    expect(debugErrors()).toEqual([]);
    await click('Update failed');
    expect(dialog()?.querySelector('p[role="status"]')?.textContent).toBe('Update check failed.');
    expect(dialog()?.querySelector('[role="alert"]')?.textContent).toBe('gh: offline');
    checks = [staged('261104-cccccccc')];
    await click('Retry', dialog());
    expect(calls('check_update')).toHaveLength(1);
    expect(text()).toBe('Update client');
  });

  it("says in the dialog why the host refused the dialog's Retry", async () => {
    await publish(failed);
    await click('Update failed');
    checks = [new Error('Updates are disabled in test and background instances')];
    await click('Retry', dialog());
    expect(dialog()?.querySelector('[role="alert"]')?.textContent).toBe(
      'Error: Updates are disabled in test and background instances',
    );
  });

  it('stays dismissed for that failure until a check succeeds, across a relaunch', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    expect(state()).toBe('none');
    // The next check fails the same way: still dismissed.
    await publish(checking);
    await publish(failed);
    expect(state()).toBe('none');
    // A relaunch starts with no check run and no error: that ends nothing,
    // and its first check failing the same way stays dismissed.
    await act(async () => root.unmount());
    root = createRoot(container);
    status = current;
    await render();
    expect(localStorage.getItem(FAILURE_DISMISSED)).not.toBeNull();
    await publish(checking);
    await publish(failed);
    expect(state()).toBe('none');
    // A check that succeeds ends the failure; the next one shows again.
    await publish(checking);
    await publish(current);
    expect(localStorage.getItem(FAILURE_DISMISSED)).toBeNull();
    await publish(checking);
    await publish(failed);
    expect(text()).toBe('Update failed');
  });

  it('sees a check end even when its statuses arrive in one render', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await act(async () => {
      handlers.get('river-pilot-update')!({ payload: checking });
      handlers.get('river-pilot-update')!({ payload: current });
    });
    expect(localStorage.getItem(FAILURE_DISMISSED)).toBeNull();
    await publish(failed);
    expect(text()).toBe('Update failed');
  });

  it('sees a check succeed even when the next check fails in the same render', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await act(async () => {
      for (const payload of [checking, current, checking, failed])
        handlers.get('river-pilot-update')!({ payload });
    });
    await settle();
    expect(text()).toBe('Update failed');
  });

  it('ends no dismissal on a clean status after a failed check, which no check sent', async () => {
    // A channel switch publishes a clean idle status with no check behind it.
    await publish(failed);
    await click('Dismiss update failure');
    await publish(checking);
    await publish(failed);
    await publish(current);
    expect(localStorage.getItem(FAILURE_DISMISSED)).not.toBeNull();
    await publish(failed);
    expect(state()).toBe('none');
  });

  it('keeps a dismissal made after a pass whose next check was already running', async () => {
    await publish(failed);
    await act(async () => {
      for (const payload of [checking, current, checking])
        handlers.get('river-pilot-update')!({ payload });
    });
    await settle();
    // The check under way keeps the failure on screen, and it is dismissed now.
    expect(text()).toBe('Update failed');
    await click('Dismiss update failure');
    await publish(failed);
    expect(state()).toBe('none');
  });

  it('keeps a dismissal when checks that each fail the same way arrive in one render', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await act(async () => {
      for (const payload of [checking, failed, checking, failed])
        handlers.get('river-pilot-update')!({ payload });
    });
    await settle();
    expect(state()).toBe('none');
  });

  it('ends a dismissal when another failure comes, so the first shows again when it returns', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await publish({ ...current, error: 'minisign: bad signature', failed: 'download' });
    expect(control()!.querySelector<HTMLButtonElement>('.update-failed')!.title).toBe(
      'Update download failed: minisign: bad signature',
    );
    await publish(failed);
    expect(control()!.querySelector<HTMLButtonElement>('.update-failed')!.title).toBe(
      'Update check failed: gh: offline',
    );
  });

  it('keeps a failure on screen through a check while the bar switches to a thread', async () => {
    await publish(failed);
    await publish(checking);
    await render(thread);
    expect(text()).toBe('Update failed');
  });

  it('sees a check end that finished as the bar switched to a thread', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await publish(checking);
    await act(async () => {
      handlers.get('river-pilot-update')!({ payload: current });
      root.render(<Harness selected={thread} />);
    });
    expect(localStorage.getItem(FAILURE_DISMISSED)).toBeNull();
    await publish(failed);
    expect(text()).toBe('Update failed');
  });

  it('sees a check end that was under way when the window loaded', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await act(async () => root.unmount());
    root = createRoot(container);
    status = checking;
    await render();
    await settle();
    await publish(current);
    expect(localStorage.getItem(FAILURE_DISMISSED)).toBeNull();
    await publish(failed);
    expect(text()).toBe('Update failed');
  });

  it('ends a dismissed failure when a check stages a build', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await publish(checking);
    await publish(staged('261104-cccccccc'));
    expect(text()).toBe('Update client');
    expect(localStorage.getItem(FAILURE_DISMISSED)).toBeNull();
    // The staged build goes (another channel, say) and the same failure comes back.
    await publish(checking);
    await publish(failed);
    expect(text()).toBe('Update failed');
  });

  it('names the failure by its kind, even when the error reads the same', async () => {
    await publish(failed);
    await click('Dismiss update failure');
    await publish({ ...current, error: 'gh: offline', failed: 'download' });
    expect(control()!.querySelector<HTMLButtonElement>('.update-failed')!.title).toBe(
      'Update download failed: gh: offline',
    );
  });

  it('names an install the installer rolled back, in the control and the dialog', async () => {
    const error = 'River Pilot 261103-bbbbbbbb never launched; restored 261102-aaaaaaaa';
    await publish({ ...current, error, failed: 'install' });
    expect(control()!.querySelector<HTMLButtonElement>('.update-failed')!.title).toBe(
      `Update did not install: ${error}`,
    );
    await click('Update failed');
    expect(dialog()?.querySelector('p[role="status"]')?.textContent).toBe(
      'Update did not install.',
    );
    expect(dialog()?.querySelector('[role="alert"]')?.textContent).toBe(error);
  });

  it('stays on screen while a background check runs, rather than blinking away', async () => {
    await publish(failed);
    await publish(checking);
    expect(text()).toBe('Update failed');
  });

  it('gives way to a staged build', async () => {
    await publish({ ...staged('261103-bbbbbbbb'), error: 'gh: offline', failed: 'check' });
    expect(text()).toBe('Update client');
  });

  it('says why the installer reopened this build instead of the staged one', async () => {
    const error = 'River Pilot 261103-bbbbbbbb was not installed: Access is denied. (os error 5)';
    status = { ...staged('261103-bbbbbbbb'), error, failed: 'install' };
    await publish(status);
    expect(state()).toBe('restart-failed');
    expect(alert()).toBe(`Restart failed: ${error}`);
    await click('Dismiss restart failure');
    expect(text()).toBe('Update client');
    // Trying again ends the dismissal: failing the same way, the window that opens next says so.
    await click('Update client');
    await settle();
    expect(calls('install_update')).toHaveLength(1);
    await act(async () => root.unmount());
    root = createRoot(container);
    await render();
    expect(alert()).toBe(`Restart failed: ${error}`);
  });

  it("leaves a restart's own failure to the restart and the dialog", async () => {
    await publish({ ...current, error: 'apply failed', failed: 'restart' });
    expect(state()).toBe('none');
  });

  it('shows nothing for a development build', async () => {
    await publish({ ...failed, development: true, installedChannel: 'dev' });
    expect(state()).toBe('none');
  });
});

describe('status bar update channel agreement', () => {
  it('shows Main in both status bar and update dialog when a release DMG runs on the Main channel', async () => {
    await publish({
      currentBuildId: '261204-3289ca67',
      installedChannel: 'release',
      channel: 'main',
      development: false,
      available: null,
      phase: 'idle',
      received: 0,
      total: null,
      error: null,
    });
    expect(channelButton().textContent).toBe('Main');
    expect(channelButton().title).toBe(
      'Update channel: Main · Installed build: 261204-3289ca67 (Release). Open update settings.',
    );
    await act(async () => channelButton().click());
    const select = dialog()!.querySelector<HTMLSelectElement>(
      'select[aria-label="Update channel"]',
    )!;
    expect(select.value).toBe('main');
  });

  it('updates the status bar live when switching channels in the update dialog and stays put on failure', async () => {
    const releaseBuildOnRelease: UpdateStatus = {
      currentBuildId: '261204-3289ca67',
      installedChannel: 'release',
      channel: 'release',
      development: false,
      available: null,
      phase: 'idle',
      received: 0,
      total: null,
      error: null,
    };
    await publish(releaseBuildOnRelease);
    expect(channelButton().textContent).toBe('Release');
    expect(channelButton().title).toBe(
      'Update channel: Release · Installed build: 261204-3289ca67. Open update settings.',
    );

    await act(async () => channelButton().click());
    const select = dialog()!.querySelector<HTMLSelectElement>(
      'select[aria-label="Update channel"]',
    )!;
    expect(select.value).toBe('release');

    // A failed save leaves both dialog and status bar on the persisted channel.
    channelSaves = [new Error('disk full')];
    await act(async () => {
      select.value = 'main';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await settle();
    expect(select.value).toBe('release');
    expect(channelButton().textContent).toBe('Release');

    // Saving Main updates both the dialog and the status bar live.
    const releaseBuildOnMain: UpdateStatus = { ...releaseBuildOnRelease, channel: 'main' };
    channelSaves = [releaseBuildOnMain];
    await act(async () => {
      select.value = 'main';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await settle();
    expect(select.value).toBe('main');
    expect(channelButton().textContent).toBe('Main');
    expect(channelButton().title).toBe(
      'Update channel: Main · Installed build: 261204-3289ca67 (Release). Open update settings.',
    );

    // Switching back to Release updates both live and drops the mismatch suffix.
    channelSaves = [releaseBuildOnRelease];
    await act(async () => {
      select.value = 'release';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await settle();
    expect(select.value).toBe('release');
    expect(channelButton().textContent).toBe('Release');
    expect(channelButton().title).toBe(
      'Update channel: Release · Installed build: 261204-3289ca67. Open update settings.',
    );
  });

  it('keeps Dev build in the status bar for development builds regardless of saved channel', async () => {
    await publish({
      currentBuildId: 'Development',
      installedChannel: 'dev',
      channel: 'main',
      development: true,
      available: null,
      phase: 'idle',
      received: 0,
      total: null,
      error: null,
    });
    expect(channelButton().textContent).toBe('Dev build');
    expect(channelButton().title).toBe(
      'Installed build: Development · Update channel: Main. Open update settings.',
    );
  });
});
