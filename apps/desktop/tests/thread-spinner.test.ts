// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Markdown } from '../src/Markdown';
import { PlanStrip } from '../src/PlanStrip';
import { RunningWork } from '../src/RunningWork';
import { ThreadChip } from '../src/ThreadChip';
import { ThreadIndicator } from '../src/ThreadIndicator';
import {
  LiveTasks,
  registerSpinner,
  registerThreadSpinner,
  trackWindowVisibility,
} from '../src/threadSpinner';
import type { Artifact, Item, Thread } from '../src/types';

vi.mock('../src/api', () => ({
  act: vi.fn(),
  workflow: vi.fn(() => Promise.resolve(undefined)),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

function mockMotion(initial = false) {
  let matches = initial;
  const listeners = new Set<() => void>();
  const query = {
    get matches() {
      return matches;
    },
    media: '(prefers-reduced-motion: reduce)',
    addEventListener: (_event: string, listener: () => void) => {
      listeners.add(listener);
    },
    removeEventListener: (_event: string, listener: () => void) => {
      listeners.delete(listener);
    },
  };
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: vi.fn(() => query),
  });
  return {
    set(next: boolean) {
      matches = next;
      for (const listener of listeners) listener();
    },
    listenerCount() {
      return listeners.size;
    },
  };
}

function mockIntersectionObserver() {
  const observed = new Set<Element>();
  let callback: IntersectionObserverCallback | undefined;
  let disconnects = 0;
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      constructor(cb: IntersectionObserverCallback) {
        callback = cb;
      }
      observe(el: Element) {
        observed.add(el);
      }
      unobserve(el: Element) {
        observed.delete(el);
      }
      disconnect() {
        disconnects += 1;
        observed.clear();
        callback = undefined;
      }
    },
  );
  return {
    observed,
    disconnects: () => disconnects,
    trigger(target: Element, isIntersecting: boolean) {
      callback?.(
        [{ target, isIntersecting } as IntersectionObserverEntry],
        {} as IntersectionObserver,
      );
    },
  };
}

function setDocumentHidden(value: boolean) {
  Object.defineProperty(document, 'hidden', { configurable: true, value });
  document.dispatchEvent(new Event('visibilitychange'));
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  mockIntersectionObserver();
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
  delete document.documentElement.dataset.windowHidden;
});

it('runs zero timers, rAF callbacks, or DOM scans both idle and with active spinners', () => {
  vi.useFakeTimers();
  mockMotion(false);
  const querySpy = vi.spyOn(document, 'querySelectorAll');
  const rafSpy = vi.spyOn(window, 'requestAnimationFrame');

  const arc = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
  const spinner = document.createElement('span');

  vi.advanceTimersByTime(2000);
  expect(vi.getTimerCount()).toBe(0);

  const stopArc = registerThreadSpinner(arc);
  const stopSpinner = registerSpinner(spinner);
  try {
    vi.advanceTimersByTime(2000);
    expect(vi.getTimerCount()).toBe(0);
    expect(arc.getAttribute('stroke-dashoffset')).toBeNull();
    expect(arc.getAttribute('data-spinning')).toBe('true');
    expect(spinner.getAttribute('data-spinning')).toBe('true');
  } finally {
    stopArc();
    stopSpinner();
  }

  expect(vi.getTimerCount()).toBe(0);
  expect(querySpy).not.toHaveBeenCalled();
  expect(rafSpy).not.toHaveBeenCalled();
});

it('synchronizes CSS spinner-turn animations to document timeline origin without inline style mutations', async () => {
  vi.useFakeTimers();
  mockMotion(false);
  const io = mockIntersectionObserver();

  const firstArc = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
  const secondArc = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
  const rotating = document.createElement('span');
  const firstAnim = { animationName: 'spinner-turn', playState: 'running', startTime: 250 };
  const secondAnim = { animationName: 'spinner-turn', playState: 'running', startTime: 610 };
  const rotatingAnim = { animationName: 'spinner-turn', playState: 'running', startTime: 330 };
  firstArc.getAnimations = () => [firstAnim as unknown as Animation];
  secondArc.getAnimations = () => [secondAnim as unknown as Animation];
  rotating.getAnimations = () => [rotatingAnim as unknown as Animation];

  const stopFirst = registerThreadSpinner(firstArc);
  const stopRotating = registerSpinner(rotating);
  expect(vi.getTimerCount()).toBe(0);

  try {
    await Promise.resolve();
    expect(firstArc.getAttribute('data-spinning')).toBe('true');
    expect(firstArc.getAttribute('stroke-dashoffset')).toBeNull();
    expect(firstAnim.startTime).toBe(0);
    expect(rotating.getAttribute('data-spinning')).toBe('true');
    expect(rotating.style.transform).toBe('');
    expect(rotatingAnim.startTime).toBe(0);

    const stopSecond = registerThreadSpinner(secondArc);
    await Promise.resolve();
    expect(secondArc.getAttribute('data-spinning')).toBe('true');
    expect(secondAnim.startTime).toBe(0);

    stopSecond();
    expect(secondArc.getAttribute('data-spinning')).toBeNull();
    expect(firstArc.getAttribute('data-spinning')).toBe('true');
  } finally {
    stopFirst();
    stopRotating();
  }

  expect(firstArc.getAttribute('data-spinning')).toBeNull();
  expect(rotating.getAttribute('data-spinning')).toBeNull();
  expect(io.observed.size).toBe(0);
  expect(io.disconnects()).toBe(1);
});

it('pauses off-screen sidebar thread spinners via IntersectionObserver and resumes when visible', () => {
  mockMotion(false);
  const io = mockIntersectionObserver();

  const indicator = document.createElement('span');
  indicator.className = 'thread-indicator running';
  const arc = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const circle = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
  arc.appendChild(circle);
  indicator.appendChild(arc);
  document.body.appendChild(indicator);

  const spinner = document.createElement('span');
  document.body.appendChild(spinner);

  const stopArc = registerThreadSpinner(arc);
  const stopSpinner = registerSpinner(spinner);
  try {
    // Sidebar SVG arcs observe their host `.thread-indicator` box for reliable WebKit intersection checks.
    expect(io.observed.has(indicator)).toBe(true);
    expect(io.observed.has(spinner)).toBe(false);
    expect(arc.getAttribute('data-spinner-paused')).toBeNull();
    expect(spinner.getAttribute('data-spinner-paused')).toBeNull();

    io.trigger(indicator, false);
    expect(arc.getAttribute('data-spinner-paused')).toBe('true');
    expect(spinner.getAttribute('data-spinner-paused')).toBeNull();

    io.trigger(indicator, true);
    expect(arc.getAttribute('data-spinner-paused')).toBeNull();

    // Document hidden pauses all spinners until visible again, while off-screen stays paused.
    io.trigger(indicator, false);
    setDocumentHidden(true);
    expect(arc.getAttribute('data-spinner-paused')).toBe('true');
    expect(spinner.getAttribute('data-spinner-paused')).toBe('true');

    setDocumentHidden(false);
    expect(arc.getAttribute('data-spinner-paused')).toBe('true');
    expect(spinner.getAttribute('data-spinner-paused')).toBeNull();

    io.trigger(indicator, true);
    expect(arc.getAttribute('data-spinner-paused')).toBeNull();
  } finally {
    stopArc();
    stopSpinner();
  }

  expect(arc.getAttribute('data-spinner-paused')).toBeNull();
  expect(spinner.getAttribute('data-spinner-paused')).toBeNull();
  expect(io.observed.size).toBe(0);
});

it('ignores queued IntersectionObserver notifications for unregistered targets', () => {
  mockMotion(false);
  const io = mockIntersectionObserver();

  const first = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
  const second = document.createElementNS('http://www.w3.org/2000/svg', 'circle');

  const stopFirst = registerThreadSpinner(first);
  const stopSecond = registerThreadSpinner(second);
  try {
    // Unregister first while second keeps the shared observer alive, then deliver a stale callback.
    stopFirst();
    io.trigger(first, false);

    // Re-registering first must start unpaused (stale callback did not re-add it to offscreenTargets).
    const restartFirst = registerThreadSpinner(first);
    try {
      expect(first.getAttribute('data-spinner-paused')).toBeNull();
    } finally {
      restartFirst();
    }
  } finally {
    stopSecond();
  }

  expect(io.observed.size).toBe(0);
});

it('pauses spinners while the document is hidden and mirrors root visibility attribute', async () => {
  const motion = mockMotion(false);
  const spinner = document.createElement('span');
  const anim = {
    animationName: 'spinner-turn',
    playState: 'paused',
    startTime: null as number | null,
  };
  spinner.getAnimations = () => [anim as unknown as Animation];
  const stopTracking = trackWindowVisibility();

  setDocumentHidden(true);
  expect(document.documentElement.dataset.windowHidden).toBe('true');
  const stop = registerSpinner(spinner);
  try {
    await Promise.resolve();
    expect(spinner.getAttribute('data-spinning')).toBe('true');
    expect(spinner.getAttribute('data-spinner-paused')).toBe('true');
    // Never assigns startTime while paused (which would resume a paused Web Animation).
    expect(anim.startTime).toBeNull();

    anim.playState = 'running';
    setDocumentHidden(false);
    await Promise.resolve();
    expect(document.documentElement.dataset.windowHidden).toBeUndefined();
    expect(spinner.getAttribute('data-spinner-paused')).toBeNull();
    expect(anim.startTime).toBe(0);

    setDocumentHidden(true);
    expect(document.documentElement.dataset.windowHidden).toBe('true');
    expect(spinner.getAttribute('data-spinner-paused')).toBe('true');
  } finally {
    stop();
    stopTracking();
  }

  expect(document.documentElement.dataset.windowHidden).toBeUndefined();
  expect(motion.listenerCount()).toBe(0);
});

it('suspends spinner attributes and observers under prefers-reduced-motion and handles runtime toggles', () => {
  const motion = mockMotion(true);
  const io = mockIntersectionObserver();
  vi.spyOn(performance, 'now').mockReturnValue(200);
  const arc = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
  const spinner = document.createElement('span');

  const stopArc = registerThreadSpinner(arc);
  const stopSpinner = registerSpinner(spinner);
  try {
    expect(arc.getAttribute('data-spinning')).toBeNull();
    expect(spinner.getAttribute('data-spinning')).toBeNull();
    expect(io.observed.size).toBe(0);

    motion.set(false);
    expect(arc.getAttribute('data-spinning')).toBe('true');
    expect(spinner.getAttribute('data-spinning')).toBe('true');
    expect(io.observed.size).toBe(1);

    motion.set(true);
    expect(arc.getAttribute('data-spinning')).toBeNull();
    expect(spinner.getAttribute('data-spinning')).toBeNull();
    expect(io.observed.size).toBe(0);
  } finally {
    stopArc();
    stopSpinner();
  }

  expect(motion.listenerCount()).toBe(0);
});

it('activates and clears CSS spinners cleanly across React spinner consumers with zero timers', async () => {
  vi.useFakeTimers();
  mockMotion(false);
  vi.spyOn(performance, 'now').mockReturnValue(400);
  const querySpy = vi.spyOn(document, 'querySelectorAll');

  const container = document.body.appendChild(document.createElement('div'));
  const scroller = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);

  const plan: Artifact = {
    id: 'plan-1',
    threadId: 't-1',
    kind: 'plan',
    title: 'Plan',
    summary: '',
    text: '',
    revision: 1,
    at: '2026-12-17T00:00:00Z',
    state: 'active',
    todos: [{ id: '1', content: 'Step 1', status: 'in_progress' }],
  };
  const runningItem: Item = {
    id: 'call-1',
    threadId: 't-1',
    kind: 'tool',
    state: 'running',
    text: '',
    tool: { name: 'bash', arguments: { command: 'pnpm test' } },
  };
  const runningThread = {
    id: 't-1',
    title: 'Thread',
    status: 'running',
    runningTools: ['call-1'],
  } as Thread;

  try {
    // Idle indicator + completed plan + non-live task list: zero timers, no spinning attrs.
    await act(async () =>
      root.render(
        createElement(
          'div',
          null,
          createElement(ThreadIndicator, { status: 'idle', unread: false }),
          createElement(
            LiveTasks.Provider,
            { value: false },
            createElement(Markdown, { text: '- [x] Done\n- [ ] Waiting' }),
          ),
        ),
      ),
    );
    expect(vi.getTimerCount()).toBe(0);
    expect(container.querySelector('[data-spinning]')).toBeNull();

    // Mount all spinner surfaces simultaneously: still zero JS timers.
    await act(async () =>
      root.render(
        createElement(
          'div',
          null,
          createElement(ThreadIndicator, { status: 'running', unread: false }),
          createElement(PlanStrip, { artifacts: [plan], open: () => {} }),
          createElement(RunningWork, {
            thread: runningThread,
            items: [runningItem],
            scroller: { current: scroller },
            fail: () => {},
            showItem: () => {},
          }),
          createElement(
            LiveTasks.Provider,
            { value: true },
            createElement(Markdown, { text: '- [/] Explicit\n- [ ] Open' }),
          ),
          createElement(
            LiveTasks.Provider,
            { value: true },
            createElement(Markdown, { text: '- [x] Done\n- [ ] Next live' }),
          ),
        ),
      ),
    );
    expect(vi.getTimerCount()).toBe(0);

    const arc = container.querySelector<SVGElement>('.thread-spinner-arc')!;
    const planMark = container.querySelector<HTMLElement>('.plan-task-mark')!;
    const toolSpinner = container.querySelector<HTMLElement>('.running-spinner')!;
    const taskMarks = [...container.querySelectorAll<HTMLElement>('.task-mark')];
    expect(arc.getAttribute('data-spinning')).toBe('true');
    expect(arc.getAttribute('stroke-dashoffset')).toBeNull();
    expect(planMark.getAttribute('data-spinning')).toBe('true');
    expect(toolSpinner.getAttribute('data-spinning')).toBe('true');
    // Explicit [/] spins, its sibling [ ] does not; in the second list [x] does not, live [ ] spins.
    expect(taskMarks.map((el) => el.getAttribute('data-spinning'))).toEqual([
      'true',
      null,
      null,
      'true',
    ]);

    // Turning live tasks off on the same mounted Markdown subtree keeps the DOM node
    // and clears its spinning attribute.
    await act(async () =>
      root.render(
        createElement(
          'div',
          null,
          createElement(ThreadIndicator, { status: 'idle', unread: false }),
          null,
          null,
          null,
          createElement(
            LiveTasks.Provider,
            { value: false },
            createElement(Markdown, { text: '- [x] Done\n- [ ] Next live' }),
          ),
        ),
      ),
    );
    const retainedMark = container.querySelectorAll<HTMLElement>('.task-mark')[1];
    expect(retainedMark).toBe(taskMarks[3]);
    expect(retainedMark.getAttribute('data-spinning')).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
    expect(querySpy).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    container.remove();
    scroller.remove();
  }

  expect(vi.getTimerCount()).toBe(0);
});

it('keeps closed ThreadChip tooltips inactive and animates only while open', async () => {
  vi.useFakeTimers();
  mockMotion(false);
  vi.spyOn(performance, 'now').mockReturnValue(500);

  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  try {
    await act(async () =>
      root.render(
        createElement(ThreadChip, {
          thread: {
            kind: 'thread',
            id: 't-hist',
            label: 'Historical running thread',
            title: 'Historical running thread',
            status: 'running',
          },
        }),
      ),
    );

    const tooltip = document.body.querySelector<HTMLElement>('.thread-tooltip')!;
    const arc = tooltip.querySelector<SVGElement>('.thread-spinner-arc')!;
    expect(arc).not.toBeNull();
    expect(arc.getAttribute('data-spinning')).toBeNull();
    expect(vi.getTimerCount()).toBe(0);

    await act(async () => {
      const openEvent = new Event('toggle');
      Object.defineProperty(openEvent, 'newState', { value: 'open' });
      tooltip.dispatchEvent(openEvent);
    });
    expect(arc.getAttribute('data-spinning')).toBe('true');
    expect(vi.getTimerCount()).toBe(0);

    await act(async () => {
      const closeEvent = new Event('toggle');
      Object.defineProperty(closeEvent, 'newState', { value: 'closed' });
      tooltip.dispatchEvent(closeEvent);
    });
    expect(arc.getAttribute('data-spinning')).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }

  expect(vi.getTimerCount()).toBe(0);
});

it('rotates a 16x16 <svg> CSS box around 50% 50% rather than an inner SVG <circle>', async () => {
  mockMotion(false);
  const io = mockIntersectionObserver();
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.appendChild(style);
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);

  try {
    await act(async () =>
      root.render(createElement(ThreadIndicator, { status: 'running', unread: true })),
    );

    const indicator = container.querySelector<HTMLElement>('.thread-indicator')!;
    const arc = container.querySelector<SVGElement>('.thread-spinner-arc')!;
    const arcCircle = arc.querySelector('circle')!;
    const unreadDot = container.querySelector<SVGCircleElement>('.thread-unread-center')!;
    const staticSvg = unreadDot.ownerSVGElement!;

    // The rotating node must be the 16x16 <svg> CSS box, never an inner <circle>,
    // so WebKit cannot shift transform-origin onto the <circle>'s fill-box and clip the arc.
    expect(arc.tagName.toLowerCase()).toBe('svg');
    expect(arc.parentElement).toBe(indicator);
    expect(arc.getAttribute('viewBox')).toBe('0 0 16 16');
    expect(arc.getAttribute('data-spinning')).toBe('true');
    expect(arcCircle.getAttribute('data-spinning')).toBeNull();
    expect(arcCircle.getAttribute('cx')).toBe('8');
    expect(arcCircle.getAttribute('cy')).toBe('8');

    const arcStyle = getComputedStyle(arc);
    expect(['50% 50%', 'center']).toContain(arcStyle.transformOrigin);
    expect(arcStyle.width).toBe('16px');
    expect(arcStyle.height).toBe('16px');
    expect(arcStyle.gridArea).toBe('1 / 1');

    // Inspect top-level stylesheet rules (outside @media prefers-reduced-motion,
    // which jsdom applies unconditionally in getComputedStyle) to verify only the
    // <svg> CSS box spins and neither the inner <circle> nor sibling <svg> does.
    const topLevelSpinRules = [...(style.sheet?.cssRules ?? [])].filter(
      (rule): rule is CSSStyleRule =>
        rule instanceof CSSStyleRule &&
        (rule.style.animationName === 'spinner-turn' ||
          rule.style.animation.includes('spinner-turn')),
    );
    expect(topLevelSpinRules.some((rule) => arc.matches(rule.selectorText))).toBe(true);
    expect(topLevelSpinRules.some((rule) => arcCircle.matches(rule.selectorText))).toBe(false);

    // The unread center dot stays in the non-rotating sibling <svg> in the same grid cell.
    expect(staticSvg).not.toBe(arc);
    expect(staticSvg.getAttribute('data-spinning')).toBeNull();
    expect(getComputedStyle(staticSvg).gridArea).toBe('1 / 1');
    expect(topLevelSpinRules.some((rule) => staticSvg.matches(rule.selectorText))).toBe(false);

    // Off-screen pausing observes the host .thread-indicator box.
    expect(io.observed.has(indicator)).toBe(true);
    io.trigger(indicator, false);
    expect(arc.getAttribute('data-spinner-paused')).toBe('true');
    io.trigger(indicator, true);
    expect(arc.getAttribute('data-spinner-paused')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    container.remove();
    style.remove();
  }
});
