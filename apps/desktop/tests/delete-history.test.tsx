// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { DeleteHistoryDialog, LINKED_HOSTS, NEW_IDENTITY } from '../src/DeleteHistoryDialog';
import {
  HISTORY_STORAGE,
  KEPT_STORAGE,
  OPENED_KEY,
  OUTDATED,
  UNBOUND,
  SETTLED_KEY,
  clearStoredHistory,
  deleteLocalHistory,
  followHistory,
  needsFollowing,
  renderOnStartup,
  watchHistory,
  type DeletionRecord,
  type HistoryState,
  type HistoryView,
} from '../src/localHistory';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  localStorage.clear();
  sessionStorage.clear();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const button = (name: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (candidate) => candidate.textContent === name,
  )!;

it('says what goes, what stays, what linked hosts and a synced archive folder do', async () => {
  await act(async () =>
    root.render(
      <DeleteHistoryDialog
        archiveDirectory="/Users/ada/Dropbox/River Pilot"
        remove={vi.fn()}
        close={vi.fn()}
      />,
    ),
  );
  const text = container.textContent ?? '';
  expect(text).toContain('from this computer only');
  expect(text).toContain('memory (the notes River Pilot learned from your conversations)');
  expect(text).toContain('Settings, providers, sign-ins and phone pairings stay');
  expect(text).toContain(LINKED_HOSTS);
  expect(text).toContain('/Users/ada/Dropbox/River Pilot');
  expect(text).toContain('the deletion syncs to every device that has it');
  expect(text).toContain('This cannot be undone');
});

it('says, for a full reset, that everything goes, sign-ins revoked first, and the identity is new', async () => {
  await act(async () =>
    root.render(
      <DeleteHistoryDialog archiveDirectory="" everything remove={vi.fn()} close={vi.fn()} />,
    ),
  );
  const text = container.textContent ?? '';
  expect(text).toContain('Full reset');
  expect(text).toContain('everything River Pilot keeps');
  expect(text).toContain('global instructions (AGENTS.md), themes, providers, Privacy choices');
  expect(text).toContain('every phone pairing');
  expect(text).toContain('signs out of every provider first');
  expect(text).toContain(NEW_IDENTITY);
  expect(text).not.toContain(LINKED_HOSTS);
  expect(text).toContain('This cannot be undone');
  expect(button('Reset everything')).toBeDefined();
});

it('stays open, with the reason, when it could not ask', async () => {
  const close = vi.fn();
  const remove = vi.fn(async () => {
    throw new Error('This host’s River Pilot cannot delete its history.');
  });
  await act(async () =>
    root.render(<DeleteHistoryDialog archiveDirectory="" remove={remove} close={close} />),
  );
  expect(container.textContent).toContain('its data directory');
  await act(async () => button('Delete all local history').click());
  expect(remove).toHaveBeenCalledOnce();
  expect(close).not.toHaveBeenCalled();
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('cannot delete');
  expect(button('Delete all local history').disabled).toBe(false);
});

it('keeps only how the window looks and its preferences of its own storage', () => {
  for (const key of KEPT_STORAGE) localStorage.setItem(key, 'kept');
  localStorage.setItem('river-pilot-search-query', 'secret project');
  localStorage.setItem('river-pilot-plan-draft-a-b', '{"text":"draft"}');
  localStorage.setItem('river-pilot-daily-unsaved', '["words"]');
  clearStoredHistory();
  expect(Object.keys(localStorage).sort()).toEqual([...KEPT_STORAGE].sort());
});

it('forgets usage analytics’ install, its id and what Mixpanel kept, in both deletions', () => {
  for (const everything of [false, true]) {
    localStorage.setItem('river-pilot-theme', 'dark');
    // What Mixpanel's library keeps: the install's id and properties, its opt-out mark, a queue.
    localStorage.setItem(`mp_${'f'.repeat(32)}_mixpanel`, '{"distinct_id":"$device:install"}');
    localStorage.setItem(`__mp_opt_in_out_${'f'.repeat(32)}`, '0');
    localStorage.setItem(`__mpq_${'f'.repeat(32)}_ev`, '[]');
    clearStoredHistory(localStorage, sessionStorage, everything);
    expect(Object.keys(localStorage).filter((key) => /^(mp_|__mp)/.test(key))).toEqual([]);
    expect(localStorage.getItem('river-pilot-theme')).toBe(everything ? null : 'dark');
  }
});

it('names every fixed key the window writes as kept or as history', () => {
  // Every `'river-pilot…'` literal stored under a constant or passed to storage.
  const sources = import.meta.glob('../src/**/*.{ts,tsx}', {
    query: '?raw',
    import: 'default',
    eager: true,
  });
  const fixed = new Set<string>();
  for (const [path, text] of Object.entries(sources)) {
    if (path.includes('/lab/')) continue;
    const source = text as string;
    for (const match of source.matchAll(/const [A-Z_]*KEY[A-Z_]* = '(river-pilot[^'$]*)'/g))
      fixed.add(match[1]);
    for (const match of source.matchAll(/const KEPT = '(river-pilot[^'$]*)'/g)) fixed.add(match[1]);
    for (const match of source.matchAll(
      /localStorage\.(?:get|set|remove)Item\(\s*'(river-pilot[^']*)'/g,
    ))
      fixed.add(match[1]);
    for (const match of source.matchAll(/preferenceKey="(river-pilot[^"]*)"/g)) fixed.add(match[1]);
  }
  expect(fixed.size).toBeGreaterThan(10);
  const named = new Set([...KEPT_STORAGE, ...HISTORY_STORAGE]);
  expect([...fixed].filter((key) => !named.has(key)).sort()).toEqual([]);
});

const record = (
  state: DeletionRecord['state'],
  serving = false,
  error?: string,
  id = 'one',
): DeletionRecord => ({
  state,
  id: state === 'none' ? null : id,
  serving,
  failure: error === undefined ? null : { message: error, phase: 'copied', at: null },
});

const up = (found: DeletionRecord): HistoryState => ({ answers: true, record: found });

/** Yields to the event loop: a loop that never ends still lets the test run. */
const turn = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

/** A clock the waits move, so a test waits no real time. */
function clock() {
  let now = 0;
  return {
    now: () => now,
    wait: vi.fn(async (ms: number) => {
      now += ms;
      await turn();
    }),
  };
}

it('asks, and reloads to follow the record; a refused request with no record lets the user ask again', async () => {
  const seal = vi.fn(async () => {});
  const unseal = vi.fn(async () => {});
  const reload = vi.fn();
  const { wait } = clock();
  const ask = (answer: () => Promise<unknown>) =>
    deleteLocalHistory({
      linked: async () => ({}),
      ask: answer,
      state: async () => up(found),
      ensure: async () => {},
      seal,
      unseal,
      reload,
      id: 'mine',
      wait,
    });
  let found = record('requested', false, undefined, 'mine');
  await ask(async () => ({ id: 'mine' }));
  expect(seal).toHaveBeenCalledOnce();
  expect(reload).toHaveBeenCalledOnce();
  expect(unseal).not.toHaveBeenCalled();

  // Its answer lost, but the record says the daemon has it: under way.
  reload.mockClear();
  await ask(async () => {
    throw new Error('The link to this computer closed');
  });
  expect(reload).toHaveBeenCalledOnce();

  // Refused, and no record, or only an earlier deletion's, done: nothing is
  // under way; the user may ask again.
  for (const none of [record('none'), record('done', true, undefined, 'earlier')]) {
    found = none;
    reload.mockClear();
    unseal.mockClear();
    await expect(
      ask(async () => {
        throw new Error('Only this computer’s user may delete its history');
      }),
    ).rejects.toThrow('Only this computer');
    expect(reload).not.toHaveBeenCalled();
    expect(unseal).toHaveBeenCalledOnce();
  }

  // Another deletion not yet done: the window follows that one, its Retry
  // shown again even if the user opened River Pilot beside it.
  found = record('failed', false, 'denied', 'earlier');
  localStorage.setItem(OPENED_KEY, 'earlier');
  reload.mockClear();
  await ask(async () => {
    throw new Error('The link to this computer closed');
  });
  expect(reload).toHaveBeenCalledOnce();
  expect(localStorage.getItem(OPENED_KEY)).toBeNull();
});

it('follows a request whose answer never comes once the record shows it taken, never asking twice', async () => {
  // The daemon recorded the request, its answer was lost, and its next
  // start failed before it served: the answer never comes, the record says.
  const ask = vi.fn(() => new Promise<void>(() => {}));
  const ensure = vi.fn(async () => {});
  const reload = vi.fn();
  const unseal = vi.fn(async () => {});
  let reads = 0;
  await deleteLocalHistory({
    linked: async () => ({}),
    ask,
    state: async () =>
      ++reads < 3
        ? { answers: false, record: record('none') }
        : { answers: false, record: record('failed', false, 'denied', 'mine') },
    ensure,
    seal: async () => {},
    unseal,
    reload,
    id: 'mine',
    wait: clock().wait,
  });
  expect(ask).toHaveBeenCalledOnce();
  expect(reload).toHaveBeenCalledOnce();
  expect(unseal).not.toHaveBeenCalled();
});

it('stays in the dialog when the request is refused and no record can be read', async () => {
  let reads = 0;
  const reload = vi.fn();
  const unseal = vi.fn(async () => {});
  await expect(
    deleteLocalHistory({
      linked: async () => ({}),
      ask: async () => {
        throw new Error('permission denied');
      },
      // Read once before asking; unreadable once refused.
      state: async () => {
        if (++reads === 1) return up(record('none'));
        throw new Error('reading the data directory: permission denied');
      },
      ensure: async () => {},
      seal: async () => {},
      unseal,
      reload,
      wait: clock().wait,
    }),
  ).rejects.toThrow('permission denied');
  expect(reload).not.toHaveBeenCalled();
  expect(unseal).toHaveBeenCalledOnce();
});

it('asks nothing unless the daemon it links to is the one it follows, by their data directory', async () => {
  const ask = vi.fn(async () => ({}));
  const seal = vi.fn(async () => {});
  const asking = (linked: () => Promise<object>, state: () => Promise<HistoryState>) =>
    deleteLocalHistory({
      ask,
      linked,
      state,
      ensure: async () => {},
      seal,
      unseal: async () => {},
      reload: () => {},
      wait: clock().wait,
    });
  const bound = { ...up(record('none')), root: '/home/me/.local/share/river-pilot' };
  // Linked to another daemon than the one it follows.
  await expect(
    asking(
      async () => ({ ...record('none'), root: '/home/me/.local/share/river-pilot-dev' }),
      async () => bound,
    ),
  ).rejects.toThrow('river-pilot-dev');
  // Bound to no daemon on this computer.
  await expect(
    asking(
      async () => record('none'),
      async () => ({ ...up(record('none')), unbound: 'a daemon on "vm"' }),
    ),
  ).rejects.toThrow(UNBOUND);
  // A daemon too old to know the deletion.
  await expect(
    asking(
      async () => {
        throw new Error('Unknown backend operation: delete_local_history_status');
      },
      async () => bound,
    ),
  ).rejects.toThrow(OUTDATED);
  // What it follows cannot be read.
  await expect(
    asking(
      async () => record('none'),
      async () => {
        throw new Error(
          'the daemon on /run/user/1000/river-pilot-daemon.sock keeps its data in /x',
        );
      },
    ),
  ).rejects.toThrow('keeps its data');
  expect(ask).not.toHaveBeenCalled();
  expect(seal).not.toHaveBeenCalled();
  // The same daemon: asked.
  await asking(
    async () => ({ ...record('none'), root: bound.root }),
    async () => bound,
  );
  expect(ask).toHaveBeenCalledOnce();
});

it('starts a daemon that is gone while its answer is out, one start at a time', async () => {
  let answer!: () => void;
  const ask = vi.fn(
    () =>
      new Promise<void>((resolve) => {
        answer = resolve;
      }),
  );
  // A start that takes long: never waited on, never started twice over.
  const ensure = vi.fn(() => new Promise<void>(() => {}));
  let turns = 0;
  const reload = vi.fn();
  await deleteLocalHistory({
    linked: async () => ({}),
    ask,
    state: async () => {
      if (++turns === 4) answer();
      return { answers: false, record: record('none') };
    },
    ensure,
    seal: async () => {},
    unseal: async () => {},
    reload,
    wait: clock().wait,
  });
  expect(ensure).toHaveBeenCalledOnce();
  expect(reload).toHaveBeenCalledOnce();
});

/** Follows with `state`, keeping what it renders. */
function following(state: () => Promise<HistoryState>, wait = clock().wait) {
  const views: HistoryView[] = [];
  const calls = {
    ensure: vi.fn(async () => {}),
    retry: vi.fn(async () => {}),
    clearCompose: vi.fn(async () => {}),
    unseal: vi.fn(async () => {}),
  };
  const done = followHistory({ state, render: (view) => views.push(view), wait, ...calls });
  return { views, calls, done };
}

it('follows a deletion by its record: under way, then cleared for once the new store serves', async () => {
  localStorage.setItem('river-pilot-search-query', 'secret project');
  localStorage.setItem('river-pilot-theme', 'dark');
  sessionStorage.setItem('river-pilot-navigation', '{"back":[{"title":"Secret thread"}]}');
  const states = [
    { answers: false, record: record('requested') },
    up(record('requested')),
    up(record('done', true)),
  ];
  const { views, calls, done } = following(async () => states.shift()!);
  await done;
  expect(views.map((view) => view.kind)).toEqual(['deleting', 'deleting']);
  expect(calls.ensure).toHaveBeenCalledOnce();
  expect(calls.clearCompose).toHaveBeenCalledOnce();
  expect(localStorage.getItem('river-pilot-search-query')).toBeNull();
  expect(localStorage.getItem('river-pilot-theme')).toBe('dark');
  expect(sessionStorage.length).toBe(0);
  expect(localStorage.getItem(SETTLED_KEY)).toBe('one');
  expect(calls.unseal).toHaveBeenCalledOnce();

  // The same record at the next launch: nothing more is cleared.
  localStorage.setItem('river-pilot-search-query', 'new');
  const again = following(async () => up(record('done', true)));
  await again.done;
  expect(localStorage.getItem('river-pilot-search-query')).toBe('new');
  // A later deletion is cleared for, by its own id.
  const later = following(async () => up(record('done', true, undefined, 'later')));
  await later.done;
  expect(localStorage.getItem('river-pilot-search-query')).toBeNull();
  expect(localStorage.getItem(SETTLED_KEY)).toBe('later');
});

it('shows a failure with its error; Try again only asks the daemon, and Open River Pilot goes on beside it', async () => {
  localStorage.setItem('river-pilot-search-query', 'secret project');
  let found = record('failed', true, 'Removing the old history: denied');
  const { views, calls, done } = following(async () => up(found));
  await vi.waitFor(() => expect(views.at(-1)?.kind).toBe('failed'));
  const failed = views.at(-1) as Extract<HistoryView, { kind: 'failed' }>;
  expect(failed.error).toBe('Removing the old history: denied');
  // The new store serves: what the window kept of the old already went.
  expect(localStorage.getItem('river-pilot-search-query')).toBeNull();
  failed.retry();
  expect(calls.retry).toHaveBeenCalledOnce();
  found = record('failed', true, 'Removing the old history: still denied');
  await vi.waitFor(() =>
    expect((views.at(-1) as { error?: string }).error).toBe(
      'Removing the old history: still denied',
    ),
  );
  (views.at(-1) as Extract<HistoryView, { kind: 'failed' }>).open();
  await done;
  expect(localStorage.getItem(OPENED_KEY)).toBe('one');
  expect(calls.unseal).toHaveBeenCalledOnce();
  // Opened beside it: the next launch goes on beside it too.
  const next = following(async () => up(found));
  await next.done;
  expect(next.views).toEqual([]);
});

it('follows, once linked, a deletion this page has not', () => {
  expect(needsFollowing(record('none'))).toBe(false);
  expect(needsFollowing(record('requested'))).toBe(true);
  expect(needsFollowing(record('deleting', true))).toBe(true);
  expect(needsFollowing(record('done', true))).toBe(true);
  localStorage.setItem(SETTLED_KEY, 'one');
  expect(needsFollowing(record('done', true))).toBe(false);
  expect(needsFollowing(record('failed', true, 'denied'))).toBe(true);
  localStorage.setItem(OPENED_KEY, 'one');
  expect(needsFollowing(record('failed', true, 'denied'))).toBe(false);
});

/** A small seeded generator, so a failing world can be run again. */
function random(seed: number) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

it('ends showing the record as it is, whatever the daemon and the record went through', async () => {
  // A deletion goes through its phases, and fails, in any order before it
  // ends; it ends in any state, none (never asked) and done included.
  const going: DeletionRecord['state'][] = ['requested', 'deleting', 'failed'];
  const ending: DeletionRecord['state'][] = ['none', 'requested', 'deleting', 'failed', 'done'];
  for (let seed = 1; seed <= 200; seed++) {
    localStorage.clear();
    sessionStorage.clear();
    const next = random(seed);
    const pick = <T,>(items: readonly T[]) => items[Math.floor(next() * items.length)];
    let failures = 0;
    const draw = (states = going): DeletionRecord => {
      const state = pick(states);
      const serving =
        state === 'deleting' || state === 'done' || (state === 'failed' && next() < 0.5);
      return record(state, serving, state === 'failed' ? `failure ${++failures}` : undefined);
    };
    // The world: whether the daemon answers, and the record, which change at
    // random for a while, then hold.
    let answers = next() < 0.5;
    let found = draw();
    let tick = 0;
    const settleAt = 5 + Math.floor(next() * 40);
    const held: (() => void)[] = [];
    // Starting a daemon brings one up now and then, until the world holds:
    // then a daemon that does not answer cannot be started.
    const ensure = vi.fn(async () => {
      if (tick < settleAt && next() < 0.5) answers = true;
    });
    const retry = vi.fn(async () => {
      if (tick < settleAt && next() < 0.5) found = draw();
    });
    const state = vi.fn(() => {
      if (tick >= settleAt && unreadable) return Promise.reject(new Error('no data directory'));
      if (tick < settleAt) {
        const roll = next();
        // Refused, or held by a link to a daemon that is gone.
        if (roll < 0.15) return Promise.reject(new Error('not linked'));
        if (roll < 0.3)
          return new Promise<HistoryState>((resolve) => {
            held.push(() => resolve({ answers, record: found }));
          });
      }
      return Promise.resolve({ answers, record: found });
    });
    const finalAnswers = next() < 0.5;
    const final = draw(ending);
    // Now and then the record cannot be read at all once the world holds.
    const unreadable = next() < 0.15;
    const views: HistoryView[] = [];
    let ended = false;
    const stop = new Error('stop');
    const wait = async () => {
      await Promise.resolve();
      tick += 1;
      if (tick < settleAt) {
        if (next() < 0.3) answers = !answers;
        if (next() < 0.3) found = draw();
      } else if (tick === settleAt) {
        answers = finalAnswers;
        found = final;
      }
      // A held read is answered a few turns on, as a link opening again would.
      if (held.length > 0 && next() < 0.5) held.shift()!();
      if (tick > settleAt + 40) throw stop;
    };
    const following = followHistory({
      state,
      ensure,
      retry,
      clearCompose: async () => {},
      unseal: async () => {},
      render: (view) => {
        views.push(view);
        // The user presses Try again now and then, never Open River Pilot.
        if (view.kind === 'failed' && next() < 0.3) view.retry();
      },
      wait,
    }).then(
      () => {
        ended = true;
      },
      (error: unknown) => {
        if (error !== stop) throw error;
      },
    );
    await following;
    for (const resolve of held.splice(0)) resolve();
    const where = `seed ${seed}: ${JSON.stringify({ final, finalAnswers, settleAt, unreadable })}`;
    if (unreadable && !ended) {
      // Said as it is, never as a stale record.
      expect(views.at(-1), where).toMatchObject({ kind: 'unreadable' });
      continue;
    }
    switch (final.state) {
      case 'none':
      case 'done':
        expect(ended, where).toBe(true);
        break;
      case 'requested':
      case 'deleting':
        expect(ended, where).toBe(false);
        expect(views.at(-1)?.kind, where).toBe('deleting');
        break;
      case 'failed':
        expect(ended, where).toBe(false);
        expect(views.at(-1), where).toMatchObject({
          kind: 'failed',
          error: final.failure?.message,
        });
        break;
    }
    // Whatever went before, a record whose new store serves was cleared for.
    if (final.serving && final.state !== 'none') {
      expect(localStorage.getItem(SETTLED_KEY), where).toBe(final.id);
    }
    // A daemon is started only after a turn found none answering.
    if (ensure.mock.calls.length > 0) expect(state).toHaveBeenCalled();
  }
});

it('says a record it cannot read is unreadable, initially or after one it read, and reads on', async () => {
  for (const before of [[], [up(record('deleting', true))]] as HistoryState[][]) {
    const states = [...before];
    let reads = 0;
    const { views, done } = following(async () => {
      reads += 1;
      const known = states.shift();
      if (known) return known;
      if (reads < 6) throw new Error('reading the data directory: permission denied');
      return up(record('done', true));
    });
    await done;
    expect(views.at(-1)).toMatchObject({
      kind: 'unreadable',
      error: 'Error: reading the data directory: permission denied',
    });
    expect(reads).toBe(6);
  }
});

it('keeps Try again usable once a press settles, refused or not, and for the same failure again', async () => {
  const message = document.createElement('p');
  let refuse = true;
  const retry = vi.fn(async () => {
    if (refuse) throw new Error('no daemon answers');
  });
  const open = vi.fn();
  const failed: HistoryView = { kind: 'failed', error: 'denied', retry, open };
  renderOnStartup(message, failed);
  const button = () =>
    [...message.querySelectorAll('button')].find((b) => b.textContent === 'Try again')!;
  button().click();
  expect(button().disabled).toBe(true);
  await vi.waitFor(() => expect(button().disabled).toBe(false));
  // The same failure again: the same button, still usable.
  renderOnStartup(message, failed);
  refuse = false;
  button().click();
  await vi.waitFor(() => expect(button().disabled).toBe(false));
  expect(retry).toHaveBeenCalledTimes(2);
  [...message.querySelectorAll('button')]
    .find((b) => b.textContent === 'Open River Pilot')!
    .click();
  expect(open).toHaveBeenCalledOnce();
  // Unreadable: Open River Pilot alone, and the error as it is.
  renderOnStartup(message, { kind: 'unreadable', error: 'permission denied', open });
  expect(message.textContent).toContain('permission denied');
  expect([...message.querySelectorAll('button')].map((b) => b.textContent)).toEqual([
    'Open River Pilot',
  ]);
});

it('reads again after a reconnect until a read works, then follows a deletion done meanwhile', async () => {
  const reload = vi.fn();
  let reads = 0;
  await watchHistory({
    state: async () => {
      reads += 1;
      if (reads === 1) throw new Error('not linked yet');
      return up(record('done', true));
    },
    reload,
    stopped: () => false,
    wait: clock().wait,
  });
  expect(reads).toBe(2);
  expect(reload).toHaveBeenCalledOnce();
  // A page that left the session stops reading.
  let left = false;
  const quiet = vi.fn(async () => {
    left = true;
    throw new Error('not linked');
  });
  await watchHistory({ state: quiet, reload, stopped: () => left, wait: clock().wait });
  expect(quiet).toHaveBeenCalledOnce();
});

it('says the background service is out of date when the daemon does not know the request', async () => {
  const unseal = vi.fn(async () => {});
  const reload = vi.fn();
  const state = vi.fn(async () => up(record('none')));
  await expect(
    deleteLocalHistory({
      linked: async () => ({}),
      ask: async () => {
        throw new Error('Unknown backend operation: delete_local_history');
      },
      state,
      ensure: async () => {},
      seal: async () => {},
      unseal,
      reload,
      wait: clock().wait,
    }),
  ).rejects.toThrow(OUTDATED);
  expect(unseal).toHaveBeenCalledOnce();
  expect(reload).not.toHaveBeenCalled();
});

it('shows an unreadable deletion record as failed, with Try again, and clears once it is readable', async () => {
  localStorage.setItem('river-pilot-search-query', 'secret project');
  const unreadable: DeletionRecord = {
    state: 'failed',
    id: null,
    serving: false,
    failure: {
      message: 'The deletion record is unreadable: missing field `id`',
      phase: 'done',
      at: null,
    },
  };
  let found = unreadable;
  const { views, calls, done } = following(async () => up(found));
  await vi.waitFor(() => expect(views.at(-1)?.kind).toBe('failed'));
  const failed = views.at(-1) as Extract<HistoryView, { kind: 'failed' }>;
  expect(failed.error).toContain('The deletion record is unreadable');
  expect(localStorage.getItem('river-pilot-search-query')).toBe('secret project');
  await failed.retry();
  expect(calls.retry).toHaveBeenCalledOnce();
  found = record('done', true, undefined, 'rewritten');
  await done;
  expect(localStorage.getItem('river-pilot-search-query')).toBeNull();
  expect(localStorage.getItem(SETTLED_KEY)).toBe('rewritten');
});

it('opens River Pilot beside an unreadable record for good, and follows the receipt once written again', async () => {
  const unreadable: DeletionRecord = {
    state: 'failed',
    id: null,
    serving: false,
    failure: {
      message: 'The deletion record is unreadable: missing field `id`',
      phase: 'done',
      at: null,
    },
    root: '/home/me/.local/share/river-pilot',
  };
  const first = following(async () => up(unreadable));
  await vi.waitFor(() => expect(first.views.at(-1)?.kind).toBe('failed'));
  (first.views.at(-1) as Extract<HistoryView, { kind: 'failed' }>).open();
  await first.done;
  // The next launch, and the mounted window, go on beside it.
  const next = following(async () => up(unreadable));
  await next.done;
  expect(next.views).toEqual([]);
  expect(needsFollowing(unreadable)).toBe(false);
  // The receipt written again is a deletion with an id: followed.
  expect(needsFollowing(record('done', true, undefined, 'rewritten'))).toBe(true);
});

it('takes no unreadable receipt for a request the daemon took', async () => {
  const unreadable: DeletionRecord = {
    state: 'failed',
    id: null,
    serving: false,
    failure: {
      message: 'The deletion record is unreadable: missing field `id`',
      phase: 'done',
      at: null,
    },
  };
  const reload = vi.fn();
  const unseal = vi.fn(async () => {});
  await expect(
    deleteLocalHistory({
      ask: async () => {
        throw new Error('Recording the request: Permission denied');
      },
      linked: async () => ({}),
      state: async () => up(unreadable),
      ensure: async () => {},
      seal: async () => {},
      unseal,
      reload,
      wait: clock().wait,
    }),
  ).rejects.toThrow('Recording the request');
  expect(reload).not.toHaveBeenCalled();
  expect(unseal).toHaveBeenCalledOnce();
});

it('leaves the window nothing of its own after a full reset, how it looks included', async () => {
  localStorage.setItem('river-pilot-theme', 'dark');
  localStorage.setItem('river-pilot-search-query', 'secret project');
  sessionStorage.setItem('river-pilot-navigation', '{}');
  const reset: DeletionRecord = {
    ...record('done', true, undefined, 'reset'),
    scope: 'everything',
  };
  const { calls, done } = following(async () => up(reset));
  await done;
  expect(localStorage.getItem('river-pilot-theme')).toBeNull();
  expect(localStorage.getItem('river-pilot-search-query')).toBeNull();
  expect(sessionStorage.length).toBe(0);
  expect(calls.clearCompose).toHaveBeenCalledOnce();
  expect(localStorage.getItem(SETTLED_KEY)).toBe('reset');
});

it('says the background service is out of date when the daemon does not know full resets', async () => {
  const unseal = vi.fn(async () => {});
  const reload = vi.fn();
  await expect(
    deleteLocalHistory({
      ask: async () => {
        throw new Error('Unknown backend operation: full_reset');
      },
      linked: async () => ({}),
      state: async () => up(record('none')),
      ensure: async () => {},
      seal: async () => {},
      unseal,
      reload,
      wait: clock().wait,
    }),
  ).rejects.toThrow(OUTDATED);
  expect(unseal).toHaveBeenCalledOnce();
  expect(reload).not.toHaveBeenCalled();
});
