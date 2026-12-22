import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { transcriptMotion } from '../src/transcriptMotion';

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('window', { setTimeout });
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) =>
    setTimeout(() => callback(performance.now()), 16),
  );
  vi.stubGlobal('cancelAnimationFrame', clearTimeout);
  vi.stubGlobal('getComputedStyle', () => ({ paddingTop: '14px', paddingBottom: '14px' }));
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function setup(initialScroll = 0, reduced = false, zoom?: number) {
  const preference = { matches: reduced, addEventListener: vi.fn(), removeEventListener: vi.fn() };
  vi.stubGlobal('matchMedia', () => preference);
  const floor = { style: { minHeight: '0' }, children: [] as unknown[] };
  const state = { natural: 1000, height: 400, top: 0, resizing: false, geometryNoise: 0 };
  const body = { classList: { contains: () => state.resizing } };
  vi.stubGlobal('document', { body });
  let resizeChanged = () => {};
  const disconnect = vi.fn();
  vi.stubGlobal(
    'MutationObserver',
    class {
      constructor(callback: () => void) {
        resizeChanged = callback;
      }
      observe() {}
      disconnect = disconnect;
    },
  );
  const resize = (active: boolean) => {
    state.resizing = active;
    resizeChanged();
  };
  const row = () => ({
    top: 0,
    height: 1000,
    style: { width: '', boxSizing: '' },
    getBoundingClientRect() {
      return {
        top: this.top - state.top + state.geometryNoise,
        bottom: this.top - state.top + this.height,
        height: this.height,
        width: 700,
      };
    },
    classList: { contains: () => false },
    animate: vi.fn(),
    getAnimations: () => [],
  });
  const content = {
    clientWidth: 700,
    children: [row()],
    getBoundingClientRect: () => ({ top: -state.top, height: state.natural }),
  };
  floor.children = [content];
  const viewport = {
    style: { overflowX: '' },
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    getBoundingClientRect: () => ({ top: 0, bottom: state.height }),
    get clientHeight() {
      return state.height;
    },
    clientWidth: 700,
    get scrollHeight() {
      return Math.max(
        state.height,
        Math.ceil(Math.max(state.natural, Number.parseFloat(floor.style.minHeight))) + 28,
      );
    },
    get scrollTop() {
      state.top = Math.max(0, Math.min(state.top, this.scrollHeight - state.height));
      return zoom ? Math.round(state.top) : state.top;
    },
    set scrollTop(value) {
      state.top = Math.max(
        0,
        Math.min(
          zoom ? Math.round(Math.trunc(value) * zoom) / zoom : value,
          this.scrollHeight - state.height,
        ),
      );
    },
  };
  const changed = vi.fn();
  const motion = transcriptMotion(
    viewport as unknown as HTMLElement,
    floor as unknown as HTMLElement,
    content as unknown as HTMLElement,
    initialScroll,
    changed,
  );
  return { motion, state, viewport, content, floor, changed, row, resize, disconnect };
}

describe('transcript motion', () => {
  it.each([false, true])('follows the content bottom after shrinkage, reduced=%s', (reduced) => {
    const { motion, state, viewport, content, floor, changed } = setup(0, reduced);
    for (const height of [600, 420, 100, 800]) {
      state.natural = height;
      content.children[0].height = height;
      motion.update();
      vi.advanceTimersByTime(200);
      motion.scrolled();
      motion.update();
      expect(Number.parseFloat(floor.style.minHeight)).toBe(height);
      expect(viewport.scrollTop).toBe(Math.max(0, height + 28 - state.height));
      expect(changed).toHaveBeenLastCalledWith(viewport.scrollTop, true);
    }
    motion.dispose();
  });

  it('returns to the content bottom after preserving a history anchor', () => {
    const { motion, state, viewport, content, floor, changed } = setup(500);
    motion.reflow(true);
    state.natural = 600;
    content.children[0].height = 600;
    vi.runAllTimers();
    expect(Number.parseFloat(floor.style.minHeight)).toBeGreaterThan(600);
    motion.latest();
    expect(Number.parseFloat(floor.style.minHeight)).toBe(600);
    expect(viewport.scrollTop).toBe(228);
    expect(changed).toHaveBeenLastCalledWith(228, true);
    motion.dispose();
  });

  it.each([
    { update: false, reduced: false },
    { update: true, reduced: false },
    { update: false, reduced: true },
    { update: true, reduced: true },
  ])(
    'keeps bottom follow through elastic overscroll with update=$update, reduced=$reduced',
    ({ update, reduced }) => {
      const { motion, state, viewport, floor, changed } = setup(500, reduced);
      Object.defineProperty(viewport, 'scrollTop', {
        get: () => state.top,
        set: (value: number) => {
          state.top = Math.max(0, Math.min(value, viewport.scrollHeight - viewport.clientHeight));
        },
      });
      const bottom = viewport.scrollHeight - viewport.clientHeight;
      const minimum = floor.style.minHeight;
      for (const extra of [0, 140, 60, 15, 0]) {
        state.top = bottom + extra;
        motion.scrolled();
        if (update) motion.update();
        expect(floor.style.minHeight).toBe(minimum);
        expect(changed).toHaveBeenLastCalledWith(bottom, true);
      }
      state.natural += 200;
      motion.update();
      vi.advanceTimersByTime(200);
      expect(viewport.scrollTop).toBe(viewport.scrollHeight - viewport.clientHeight);
      expect(changed).toHaveBeenLastCalledWith(viewport.scrollTop, true);
      viewport.scrollTop -= 80;
      motion.scrolled();
      const reading = viewport.scrollTop;
      state.natural += 100;
      motion.update();
      expect(viewport.scrollTop).toBe(reading);
      expect(changed).toHaveBeenLastCalledWith(reading, false);
      motion.dispose();
    },
  );

  it('does not save negative elastic positions at the top', () => {
    const { motion, state, viewport, changed } = setup(100);
    Object.defineProperty(viewport, 'scrollTop', { get: () => state.top });
    for (const top of [0, -120, -40, 0]) {
      state.top = top;
      motion.scrolled();
      motion.update();
      expect(changed).toHaveBeenLastCalledWith(0, false);
    }
    motion.dispose();
  });

  it('holds only offscreen row widths during pane resize and restores their styles', () => {
    const { motion, content, row, resize, viewport } = setup(500);
    viewport.style.overflowX = 'clip';
    const history = content.children[0];
    history.height = 200;
    history.style.width = '80%';
    history.style.boxSizing = 'content-box';
    const visible = row();
    visible.top = 200;
    visible.height = 800;
    content.children.push(visible);
    motion.update();
    resize(true);
    expect(viewport.style.overflowX).toBe('hidden');
    expect(history.style).toEqual({ width: '700px', boxSizing: 'border-box' });
    expect(visible.style.width).toBe('');
    resize(true);
    resize(false);
    expect(history.style).toEqual({ width: '80%', boxSizing: 'content-box' });
    expect(viewport.style.overflowX).toBe('clip');
    expect(visible.style.width).toBe('');
    motion.dispose();
  });

  it('releases newly visible rows when scrolling during a pane drag', () => {
    const { motion, content, row, viewport, resize } = setup(500);
    const history = content.children[0];
    history.height = 200;
    const visible = row();
    visible.top = 200;
    visible.height = 800;
    content.children.push(visible);
    motion.update();
    resize(true);
    expect(history.style.width).toBe('700px');
    viewport.scrollTop = 0;
    const scroll = viewport.addEventListener.mock.calls.find(([name]) => name === 'scroll')![1];
    scroll();
    expect(history.style.width).toBe('');
    resize(false);
    motion.dispose();
  });

  it('keeps the visible row anchored when offscreen history reflows after a drag', () => {
    const { motion, content, row, resize, viewport } = setup(500);
    const history = content.children[0];
    history.height = 200;
    const visible = row();
    visible.top = 200;
    visible.height = 800;
    content.children.push(visible);
    motion.update();
    resize(true);
    Object.defineProperty(visible, 'top', { get: () => (history.style.width ? 200 : 100) });
    const before = visible.getBoundingClientRect().top;
    resize(false);
    expect(viewport.scrollTop).toBe(400);
    expect(visible.getBoundingClientRect().top).toBe(before);
    motion.dispose();
  });

  it('releases rows revealed by resize reflow without a scroll event', () => {
    const { motion, content, row, resize } = setup(500);
    content.children[0].height = 500;
    const tail = row();
    tail.top = 1000;
    tail.height = 100;
    content.children.push(tail);
    motion.update();
    resize(true);
    expect(tail.style.width).toBe('700px');
    tail.top = 800;
    motion.update();
    expect(tail.style.width).toBe('');
    motion.dispose();
  });

  it('restores offscreen widths and disconnects drag tracking on unmount', () => {
    const { motion, content, resize, disconnect, viewport } = setup(500);
    content.children[0].height = 200;
    resize(true);
    expect(content.children[0].style.width).toBe('700px');
    motion.dispose();
    expect(content.children[0].style.width).toBe('');
    expect(viewport.style.overflowX).toBe('');
    expect(disconnect).toHaveBeenCalledOnce();
    expect(viewport.removeEventListener).toHaveBeenCalledWith('scroll', expect.any(Function));
  });

  it('rewraps a drag preview without retaining a blank scroll floor', () => {
    const { viewport, content, state, floor, motion } = setup();
    viewport.clientWidth = 800;
    motion.update();
    content.clientWidth = 800;
    content.children[0].height = 600;
    state.natural = 600;
    motion.update();
    expect(Number.parseFloat(floor.style.minHeight)).toBe(600);
    expect(viewport.scrollTop).toBe(228);
    motion.dispose();
  });
  it('preserves a worked heading when disclosure reflow precedes the native toggle', () => {
    const { state, viewport, content, motion } = setup();
    viewport.scrollTop = 32;
    motion.scrolled();
    motion.reflow(true);
    state.natural = 100;
    content.children[0].height = 100;
    motion.update();
    vi.runAllTimers();
    expect(viewport.scrollTop).toBe(32);
    state.natural = 800;
    content.children[0].height = 800;
    motion.update();
    expect(viewport.scrollTop).toBe(32);
    motion.dispose();
  });

  it.each([100, 600])(
    'leaves no blank space below a transcript shortened to %ipx while reading history',
    (height) => {
      const { state, viewport, content, floor, motion, changed } = setup(500);
      state.natural = height;
      content.children[0].height = height;
      motion.update();
      const bottom = Math.max(0, height + 28 - viewport.clientHeight);
      expect(floor.style.minHeight).toBe(`${height}px`);
      expect(viewport.scrollTop).toBe(bottom);
      expect(changed).toHaveBeenLastCalledWith(bottom, true);
      motion.dispose();
    },
  );

  it('lands at the content bottom when rows below a restored reading position measure shorter', () => {
    const { state, viewport, content, floor, motion, changed } = setup(560);
    expect(changed).toHaveBeenLastCalledWith(560, false);
    state.natural = 700;
    content.children[0].height = 700;
    motion.update();
    expect(floor.style.minHeight).toBe('700px');
    expect(viewport.scrollTop).toBe(328);
    expect(changed).toHaveBeenLastCalledWith(328, true);
    state.natural = 760;
    content.children[0].height = 760;
    motion.update();
    vi.advanceTimersByTime(200);
    expect(viewport.scrollTop).toBe(388);
    motion.dispose();
  });

  it('holds a collapsing disclosure through every frame of its animation', () => {
    const { state, viewport, content, motion } = setup(500);
    motion.reflow(true);
    for (const height of [980, 900, 800, 760]) {
      state.natural = height;
      content.children[0].height = height;
      motion.update();
      vi.runAllTimers();
      expect(viewport.scrollTop).toBe(500);
    }
    motion.dispose();
  });

  it('follows once an anchor correction lands at the content bottom', () => {
    const { state, viewport, content, motion, changed, row } = setup(560);
    const work = content.children[0];
    work.height = 500;
    const reply = row();
    reply.top = 500;
    reply.height = 500;
    content.children.push(reply);
    motion.update();
    work.height = 480;
    reply.top = 480;
    reply.height = 220;
    state.natural = 700;
    motion.update();
    expect(viewport.scrollTop).toBe(328);
    expect(changed).toHaveBeenLastCalledWith(328, true);
    state.natural = 760;
    reply.height = 280;
    motion.update();
    vi.advanceTimersByTime(200);
    expect(viewport.scrollTop).toBe(388);
    motion.dispose();
  });

  it.each([1.1, 1.2, 1.3])(
    'does not turn zoomed scrolling into layout corrections at %s',
    (zoom) => {
      const { viewport, motion, content, state } = setup(500, false, zoom);
      viewport.scrollTop = 501;
      motion.scrolled();
      const before = content.children[0].getBoundingClientRect().top;
      for (let update = 0; update < 100; update++) {
        // Content below the reading position changes while the visible row stays put.
        state.natural += 1;
        motion.update();
        expect(content.children[0].getBoundingClientRect().top).toBe(before);
      }
      motion.dispose();
    },
  );

  it('ignores rectangle rounding noise without losing small layout changes', () => {
    const { viewport, motion, content, state } = setup(500, false, 1.2);
    const row = content.children[0];
    const before = viewport.scrollTop;
    for (const noise of [-0.0001, 0.0001, 0, -0.0002, 0.0002]) {
      state.geometryNoise = noise;
      state.natural += 1;
      motion.update();
      expect(viewport.scrollTop).toBe(before);
    }
    state.geometryNoise = 0;
    // Real changes smaller than the measurement tolerance must accumulate.
    for (let step = 1; step <= 400; step++) {
      row.top = step / 100;
      state.natural += 0.01;
      motion.update();
    }
    expect(viewport.scrollTop).toBeGreaterThanOrEqual(before + 3);
    motion.dispose();
  });

  it('retains fractional anchor deltas when native scroll offsets round to pixels', () => {
    const { state, viewport, content, motion, row } = setup(500);
    Object.defineProperty(viewport, 'scrollTop', {
      get: () => state.top,
      set: (value: number) => {
        state.top = Math.round(value);
      },
    });
    const work = content.children[0];
    work.height = 200;
    const reply = row();
    reply.top = 200;
    reply.height = 800;
    content.children.push(reply);
    motion.update();
    const before = reply.getBoundingClientRect().top;
    for (let step = 1; step <= 200; step++) {
      work.height = 200 - step * 0.83;
      state.natural = work.height + reply.height;
      reply.top = work.height;
      motion.update();
      expect(Math.abs(reply.getBoundingClientRect().top - before)).toBeLessThanOrEqual(0.5);
    }
    motion.dispose();
  });

  it('holds the visible reply through every frame of offscreen work shrinking or growing', () => {
    const { state, viewport, content, motion, row } = setup(500);
    const work = content.children[0];
    work.height = 200;
    const reply = row();
    reply.top = 200;
    reply.height = 800;
    content.children.push(reply);
    motion.update();
    const before = reply.getBoundingClientRect().top;
    for (const height of [180, 140, 90, 34, 100, 200]) {
      state.natural = height + reply.height;
      work.height = height;
      reply.top = height;
      motion.update();
      expect(reply.getBoundingClientRect().top).toBe(before);
      expect(viewport.scrollTop).toBe(height + 300);
    }
    motion.dispose();
  });

  it('restores history without animating it or inventing empty scroll range', () => {
    const { viewport, content, changed } = setup(120);
    expect(viewport.scrollTop).toBe(120);
    expect(changed).toHaveBeenLastCalledWith(120, false);
    expect(content.children[0].animate).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
    const shorter = setup(2000);
    expect(shorter.viewport.scrollTop).toBe(628);
    expect(shorter.changed).toHaveBeenLastCalledWith(628, true);
  });

  it('eases upward, retargets without reversing, and never fades a row', () => {
    const { state, viewport, motion, content, row } = setup();
    state.natural += 40;
    content.children.push(row());
    motion.update();
    expect(viewport.scrollTop).toBe(628);
    vi.advanceTimersByTime(32);
    expect(viewport.scrollTop).toBeGreaterThan(628);
    expect(viewport.scrollTop).toBeLessThan(668);
    const samples = [viewport.scrollTop];
    state.natural += 40;
    motion.update();
    for (let frame = 0; frame < 13; frame++) {
      vi.advanceTimersByTime(16);
      samples.push(viewport.scrollTop);
    }
    expect(samples).toEqual([...samples].sort((a, b) => a - b));
    expect(viewport.scrollTop).toBe(708);
    expect(content.children[0].animate).not.toHaveBeenCalled();
    expect(content.children[1].animate).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('anchors existing rows when an earlier command grows after content shrinks', () => {
    const { state, viewport, motion, content, row } = setup();
    const reply = row();
    reply.top = 800;
    content.children.push(reply);
    state.natural -= 34;
    motion.update();
    const before = reply.getBoundingClientRect().top;
    state.natural += 20;
    reply.top += 20;
    motion.update();
    expect(viewport.scrollTop).toBe(614);
    expect(reply.getBoundingClientRect().top).toBe(before);
  });

  it('tracks the content bottom when a status row disappears and content grows', () => {
    const { state, viewport, motion, floor } = setup();
    state.natural -= 34;
    motion.update();
    expect(viewport.scrollTop).toBe(594);
    expect(floor.style.minHeight).toBe('966px');
    state.natural += 20;
    motion.update();
    vi.advanceTimersByTime(200);
    expect(viewport.scrollTop).toBe(614);
    state.natural += 40;
    motion.update();
    vi.advanceTimersByTime(200);
    expect(viewport.scrollTop).toBe(654);
  });

  it('cancels following for a user scroll before its scroll event arrives', () => {
    const { state, viewport, motion, changed } = setup();
    state.natural += 100;
    motion.update();
    vi.advanceTimersByTime(32);
    viewport.scrollTop = 300;
    motion.update();
    vi.advanceTimersByTime(500);
    expect(viewport.scrollTop).toBe(300);
    expect(changed).toHaveBeenLastCalledWith(300, false);
    // The jump to the latest message glides there rather than cutting.
    motion.latest(true);
    expect(viewport.scrollTop).toBe(300);
    vi.advanceTimersByTime(500);
    expect(viewport.scrollTop).toBe(728);
    expect(changed).toHaveBeenLastCalledWith(728, true);
  });

  it('preserves a user scroll that arrives in the same task as a sidebar resize', () => {
    const { viewport, motion, changed } = setup();
    viewport.scrollTop = 0;
    viewport.clientWidth += 200;
    motion.update();
    vi.advanceTimersByTime(500);
    expect(viewport.scrollTop).toBe(0);
    expect(changed).toHaveBeenLastCalledWith(0, false);
  });

  it('recalculates wrapping on pane resize instead of leaving a large empty tail', () => {
    const { state, viewport, motion, floor } = setup();
    state.natural = 700;
    viewport.clientWidth += 200;
    motion.update();
    expect(viewport.scrollTop).toBe(328);
    expect(floor.style.minHeight).toBe('700px');
  });

  it('keeps the bottom locked when the composer or queue releases viewport space', () => {
    const { state, viewport, motion, changed, floor } = setup();
    state.height += 40;
    expect(viewport.scrollTop).toBe(588);
    motion.update();
    expect(viewport.scrollTop).toBe(588);
    expect(floor.style.minHeight).toBe('1000px');
    expect(changed).toHaveBeenLastCalledWith(588, true);
  });

  it('handles a resize-induced scroll event before ResizeObserver is delivered', () => {
    const { state, viewport, motion } = setup();
    state.height += 40;
    expect(viewport.scrollTop).toBe(588);
    motion.scrolled();
    expect(viewport.scrollTop).toBe(588);
  });

  it('keeps a worked disclosure in place when the user opens it', () => {
    const { state, viewport, motion, changed } = setup();
    motion.reflow(true);
    state.natural += 500;
    vi.advanceTimersByTime(0);
    expect(viewport.scrollTop).toBe(628);
    expect(changed).toHaveBeenLastCalledWith(628, false);
  });

  it('keeps tracking the content bottom after an explicit collapse', () => {
    const { state, motion, floor } = setup();
    state.natural -= 34;
    motion.update();
    motion.reflow();
    vi.advanceTimersByTime(0);
    expect(floor.style.minHeight).toBe('966px');
    state.natural -= 34;
    motion.update();
    expect(floor.style.minHeight).toBe('932px');
  });

  it('settles within a bounded time when background animation frames are suspended', () => {
    vi.stubGlobal('requestAnimationFrame', () => 1);
    vi.stubGlobal('cancelAnimationFrame', vi.fn());
    const { state, viewport, motion } = setup();
    state.natural += 50;
    motion.update();
    vi.advanceTimersByTime(200);
    expect(viewport.scrollTop).toBe(678);
  });

  it('uses no motion under reduced motion and cancels work on disposal', () => {
    const { state, viewport, content, motion, row } = setup(0, true);
    state.natural += 40;
    content.children.push(row());
    motion.update();
    expect(viewport.scrollTop).toBe(668);
    expect(content.children[1].animate).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
    const animated = setup();
    animated.state.natural += 100;
    animated.motion.update();
    animated.motion.dispose();
    vi.advanceTimersByTime(500);
    expect(animated.viewport.scrollTop).toBe(628);
    expect(vi.getTimerCount()).toBe(0);
  });

  it('preserves collapsed-work floor padding on reflow("preserve") without inventing padding when not holding', () => {
    // 1. Reader collapsed a work block (`reflow(true)`): `holding` keeps the floor padded at scrollTop=500.
    //    An unchanged background page refresh (`reflow('preserve')`) must keep scrollTop=500 and following=false.
    const held = setup(500);
    held.motion.reflow(true);
    held.state.natural = 760;
    held.content.children[0].height = 760;
    held.motion.update();
    expect(held.viewport.scrollTop).toBe(500);
    expect(held.motion.following()).toBe(false);

    held.motion.reflow('preserve');
    held.motion.scrolled();
    held.motion.update();
    expect(held.viewport.scrollTop).toBe(500);
    expect(held.motion.following()).toBe(false);

    // 2. Reader was scrolled up WITHOUT collapsed-work padding (`holding === false`).
    //    A shrinking page refresh (`reflow('preserve')`) must NOT enable `holding` or pad blank floor space.
    const unheld = setup(500);
    expect(unheld.motion.following()).toBe(false);
    unheld.motion.reflow('preserve');
    unheld.state.natural = 760;
    unheld.content.children[0].height = 760;
    unheld.motion.update();
    expect(unheld.floor.style.minHeight).toBe('760px');
  });
});
