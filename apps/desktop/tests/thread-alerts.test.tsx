// @vitest-environment jsdom
import { act, useState } from 'react';
import { createPortal } from 'react-dom';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Actions, localActions } from '../src/hooks';
import { applyIntent } from '../src/state';
import {
  alertSummary,
  lastVisibleTranscriptItemId,
  openThreadAlerts,
  shouldShowAlertBanner,
} from '../src/threadAlerts';
import { ThreadChat } from '../src/ThreadChat';
import { ThreadIndicator } from '../src/ThreadIndicator';
import { ThreadAlertBanner } from '../src/ThreadAlertBanner';
import { ThreadPanes } from '../src/ThreadPanes';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
import { defaultConfig, type Action, type Item, type Snapshot, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => true) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const save = vi.fn(async () => makeThread());
const openPalette = vi.fn();

function makeThread(id = 'thread-alerts-1'): Thread {
  return {
    id,
    title: 'Build monitor',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

function message(threadId: string, seq: number, patch: Partial<Item> = {}): Item {
  return {
    threadId,
    seq,
    id: `item-${seq}`,
    kind: 'assistant',
    state: 'complete',
    text: `Message ${seq}`,
    ...patch,
  };
}

function systemAlert(
  threadId: string,
  seq: number,
  id: string,
  text: string,
  state: Item['state'] = 'complete',
): Item {
  return {
    threadId,
    seq,
    id,
    kind: 'system',
    state,
    text,
  };
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Element.prototype.scrollIntoView = vi.fn();
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  delete (Element.prototype as Partial<Element>).scrollIntoView;
  container.remove();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('leaves the focused thread alone for a banner dismissal or a portal, but follows Jump', async () => {
  const focus = vi.fn();
  const jump = vi.fn();
  const alerts = [systemAlert('other', 1, 'a', 'First'), systemAlert('other', 2, 'b', 'Second')];
  await act(async () =>
    root.render(
      <ThreadPanes
        panes={[
          { thread: makeThread('current'), side: 'left', focused: true },
          { thread: makeThread('other'), side: 'right', focused: false },
        ]}
        ratio={0.5}
        focus={focus}
        close={vi.fn()}
        swap={vi.fn()}
        setRatio={vi.fn()}
        chat={(_, focused) =>
          focused ? null : (
            <>
              <ThreadAlertBanner alerts={alerts} fail={fail} onJump={jump} />
              {createPortal(<button className="outside-pane">Dismiss</button>, document.body)}
            </>
          )
        }
      />,
    ),
  );
  const press = (selector: string) =>
    act(async () => {
      const target = document.querySelector<HTMLElement>(selector)!;
      target.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
      target.click();
    });
  await press('.outside-pane');
  await press('.thread-alert-dismiss');
  await press('.thread-alert-dismiss-all');
  expect(focus).not.toHaveBeenCalled();
  await press('.thread-alert-jump');
  expect(jump).toHaveBeenCalledWith('a');
  expect(focus).toHaveBeenCalledWith('other');
});

describe('threadAlerts pure helpers', () => {
  it('merges open system alerts across history and controlItems, preferring resolved copies', () => {
    const a1 = systemAlert('t', 3, 'a1', 'First alert');
    const a2 = systemAlert('t', 9, 'a2', 'Second alert');
    const other = systemAlert('other', 1, 'o1', 'Other thread');
    expect(openThreadAlerts('t', [a2, other], [a1]).map((item) => item.id)).toEqual(['a1', 'a2']);
    expect(
      openThreadAlerts('t', [{ ...a1, state: 'resolved' }, a2], [a1]).map((item) => item.id),
    ).toEqual(['a2']);
  });

  it('finds the last ordinary item, skipping welcome, resolved alerts, and docked pending items', () => {
    const alert = systemAlert('t', 10, 'a1', 'Reminder');
    expect(
      lastVisibleTranscriptItemId(
        [
          alert,
          systemAlert('t', 11, 'a2', 'Done', 'resolved'),
          { ...message('t', 12), kind: 'approval', state: 'pending' },
          { ...message('t', 13), kind: 'question', state: 'pending' },
        ],
        0,
      ),
    ).toBe('a1');
    expect(lastVisibleTranscriptItemId([alert], 1)).toBeUndefined();
    expect(lastVisibleTranscriptItemId([alert, message('t', 11, { text: '\u2063' })], 0)).toBe(
      alert.id,
    );
    expect(lastVisibleTranscriptItemId([alert, message('t', 11)], 0)).toBe('item-11');
  });

  it('hides the banner for a lone bottom alert and while a cold single-alert thread is still loading', () => {
    const alert = systemAlert('t', 10, 'a1', 'Reminder');
    const base = {
      openAlerts: [alert],
      historyLoaded: true,
      restoring: false,
      turnsShown: false,
      lastVisibleItemId: 'a1',
    };
    expect(shouldShowAlertBanner(base)).toBe(false);
    expect(shouldShowAlertBanner({ ...base, historyLoaded: false })).toBe(false);
    expect(shouldShowAlertBanner({ ...base, restoring: true })).toBe(false);
    expect(shouldShowAlertBanner({ ...base, turnsShown: true })).toBe(false);
    expect(shouldShowAlertBanner({ ...base, lastVisibleItemId: 'item-160' })).toBe(true);
    expect(
      shouldShowAlertBanner({
        ...base,
        historyLoaded: false,
        openAlerts: [alert, systemAlert('t', 11, 'a2', 'Second')],
      }),
    ).toBe(true);
    expect(shouldShowAlertBanner({ ...base, openAlerts: [] })).toBe(false);
  });

  it('collapses whitespace for alert summaries and falls back for blank text', () => {
    expect(alertSummary('  Line one\n\nLine two  ')).toBe('Line one Line two');
    expect(alertSummary('   ')).toBe('Undismissed alert');
  });
});

describe('ThreadAlertBanner in ThreadChat', () => {
  it('surfaces an alert buried > 150 messages earlier, jumps to it, and clears state.alerts and the amber diamond immediately on host confirmation', async () => {
    const thread = makeThread('buried-alert-thread');
    const buried = systemAlert(
      thread.id,
      5,
      'sys-buried',
      'Reminder: check nightly build failures on shard 3',
    );
    const tail = Array.from({ length: 100 }, (_, index) => message(thread.id, 61 + index));
    // Note: transcript_page returns only the latest 100 items (no extra server field needed),
    // matching both current and older peer daemons.
    const fetchPage = vi.fn(async (threadId: string, before?: number): Promise<TranscriptPage> => ({
      threadId,
      items: before === undefined ? tail : [buried],
      before: before === undefined ? 61 : null,
    }));
    const transcripts = createTranscriptCache(fetchPage);
    const dispatched: Action[] = [];

    let releaseGate!: () => void;
    const gate = new Promise<void>((resolve) => {
      releaseGate = resolve;
    });

    function Harness() {
      const [snapshot, setSnapshot] = useState<Snapshot>({
        threads: [thread],
        items: [buried],
        queued: [],
        activity: {},
        alerts: { [thread.id]: 1 },
      });
      const controlItems = snapshot.items.filter(
        (item) => item.threadId === thread.id && item.state !== 'resolved',
      );
      const actMock = async (action: Action) => {
        dispatched.push(action);
        if (action.action === 'dismiss_alert') {
          await gate;
          const resolved = { ...buried, state: 'resolved' as const };
          setSnapshot((current) => applyIntent(current, action));
          transcripts.apply({ kind: 'item', threadId: action.id, item: resolved });
          return resolved;
        }
        return {};
      };
      return (
        <Actions.Provider value={{ ...localActions, act: actMock }}>
          <ThreadIndicator
            status={thread.status}
            unread={thread.unread}
            alerts={snapshot.alerts[thread.id] ?? 0}
          />
          <ThreadChat
            key={thread.id}
            thread={thread}
            transcripts={transcripts}
            controlItems={controlItems}
            queued={[]}
            detailsError=""
            save={save}
            fail={fail}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </Actions.Provider>
      );
    }

    await act(async () => root.render(<Harness />));

    // Sidebar indicator shows the amber diamond before dismissal.
    expect(container.querySelector('.thread-indicator.alert')).not.toBeNull();
    // Banner surfaces the buried alert text, Jump to message, and Dismiss.
    const banner = container.querySelector<HTMLElement>('.thread-alert-banner');
    expect(banner).not.toBeNull();
    expect(banner!.textContent).toContain('Reminder: check nightly build failures on shard 3');

    // Jump to message scrolls to and highlights the alert message in the transcript.
    const jump = banner!.querySelector<HTMLButtonElement>('.thread-alert-jump')!;
    await act(async () => jump.click());
    const alertRow = container.querySelector<HTMLElement>(`[data-item-id="${buried.id}"]`)!;
    expect(alertRow).not.toBeNull();
    expect(Element.prototype.scrollIntoView).toHaveBeenCalled();
    expect(alertRow.classList.contains('search-revealed')).toBe(true);

    // Clicking Dismiss acknowledges immediately (next frame, while IPC is still held).
    const dismiss = banner!.querySelector<HTMLButtonElement>('.thread-alert-dismiss')!;
    expect(dismiss.getAttribute('aria-label')).toBe(
      'Dismiss alert: Reminder: check nightly build failures on shard 3',
    );
    await act(async () => {
      dismiss.click();
    });
    expect(dismiss.disabled).toBe(true);
    expect(dismiss.getAttribute('aria-busy')).toBe('true');
    expect(dismiss.textContent).toBe('Dismissing…');
    expect(dispatched).toEqual([{ action: 'dismiss_alert', id: thread.id, item: buried.id }]);

    // Once the host confirms, the banner, state.alerts[id], and amber diamond clear immediately without extra fetches.
    const callsBeforeConfirm = fetchPage.mock.calls.length;
    await act(async () => {
      releaseGate();
      await gate;
    });
    expect(fetchPage.mock.calls.length).toBe(callsBeforeConfirm);
    expect(container.querySelector('.thread-alert-banner')).toBeNull();
    expect(container.querySelector('.thread-indicator.alert')).toBeNull();
    expect(container.querySelector('.thread-indicator')?.getAttribute('aria-label')).toBe('Idle');
    expect(fail).not.toHaveBeenCalled();
  });

  it('does not duplicate the alert banner or flash while loading when the sole open alert is the bottom item', async () => {
    const thread = makeThread('bottom-alert-thread');
    const bottomAlert = systemAlert(thread.id, 10, 'sys-bottom', 'Wake reminder at bottom');
    let resolvePage!: (page: TranscriptPage) => void;
    const pendingPage = new Promise<TranscriptPage>((resolve) => {
      resolvePage = resolve;
    });
    const transcripts = createTranscriptCache(() => pendingPage);

    await act(async () =>
      root.render(
        <ThreadChat
          key={thread.id}
          thread={thread}
          transcripts={transcripts}
          controlItems={[bottomAlert]}
          queued={[]}
          detailsError=""
          save={save}
          fail={fail}
          config={defaultConfig}
          openPalette={openPalette}
        />,
      ),
    );

    // No cold-load flash while the first page is still in flight.
    expect(container.querySelector('.thread-alert-banner')).toBeNull();

    await act(async () => {
      resolvePage({
        threadId: thread.id,
        items: [message(thread.id, 9), bottomAlert],
        before: null,
      });
      await pendingPage;
    });

    expect(container.querySelector('.message.system')).not.toBeNull();
    expect(container.querySelector('.thread-alert-banner')).toBeNull();
  });

  it('renders multiple open alerts with Dismiss all and recovers cleanly from partial dismissal failure', async () => {
    const thread = makeThread('multi-alert-thread');
    const first = systemAlert(thread.id, 2, 'sys-1', 'First buried alert');
    const second = systemAlert(thread.id, 4, 'sys-2', 'Second buried alert');
    const tail = Array.from({ length: 100 }, (_, index) => message(thread.id, 101 + index));
    const transcripts = createTranscriptCache(async (threadId) => ({
      threadId,
      items: tail,
      before: 101,
    }));

    const dismissedIds: string[] = [];
    let failSecond = true;

    function MultiHarness() {
      const [alerts, setAlerts] = useState<Item[]>([first, second]);
      const actMock = async (action: Action) => {
        if (action.action !== 'dismiss_alert') return {};
        if (action.item === second.id && failSecond) {
          throw new Error('temporary host error');
        }
        dismissedIds.push(action.item);
        const resolved = {
          ...(action.item === first.id ? first : second),
          state: 'resolved' as const,
        };
        setAlerts((current) => current.filter((item) => item.id !== action.item));
        transcripts.apply({ kind: 'item', threadId: action.id, item: resolved });
        return resolved;
      };
      return (
        <Actions.Provider value={{ ...localActions, act: actMock }}>
          <ThreadChat
            key={thread.id}
            thread={thread}
            transcripts={transcripts}
            controlItems={alerts}
            queued={[]}
            detailsError=""
            save={save}
            fail={fail}
            config={defaultConfig}
            openPalette={openPalette}
          />
        </Actions.Provider>
      );
    }

    await act(async () => root.render(<MultiHarness />));

    const banner = container.querySelector<HTMLElement>('.thread-alert-banner-multi')!;
    expect(banner).not.toBeNull();
    expect(banner.textContent).toContain('2 undismissed alerts');
    expect(banner.textContent).toContain('First buried alert');
    expect(banner.textContent).toContain('Second buried alert');

    const dismissAll = banner.querySelector<HTMLButtonElement>('.thread-alert-dismiss-all')!;
    await act(async () => dismissAll.click());

    // First succeeded and disappeared; second failed, reported to `fail`, and stays dismissible.
    expect(dismissedIds).toEqual([first.id]);
    expect(fail).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[role="alert"]')).toBeNull();
    const remaining = container.querySelector<HTMLElement>('.thread-alert-banner')!;
    expect(remaining.textContent).toContain('Second buried alert');
    const retryButton = remaining.querySelector<HTMLButtonElement>('.thread-alert-dismiss')!;
    expect(retryButton.disabled).toBe(false);

    failSecond = false;
    await act(async () => retryButton.click());
    expect(dismissedIds).toEqual([first.id, second.id]);
    expect(container.querySelector('.thread-alert-banner')).toBeNull();
  });
});
