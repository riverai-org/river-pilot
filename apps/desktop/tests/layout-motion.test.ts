// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { moving, settleLayoutMotion } from '../src/layoutMotion';

const rect = (left: number, width: number) =>
  ({
    left,
    right: left + width,
    width,
    top: 0,
    bottom: 800,
    height: 800,
    x: left,
    y: 0,
    toJSON: () => ({}),
  }) as DOMRect;

describe('layoutMotion', () => {
  afterEach(() => {
    settleLayoutMotion();
    document.body.innerHTML = '';
    document.head.innerHTML = '';
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('cancels an in-flight pane slide and removes its column override when the window resizes', () => {
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const frames = new Map<number, FrameRequestCallback>();
    let nextFrame = 1;
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      const id = nextFrame++;
      frames.set(id, cb);
      return id;
    });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => {
      frames.delete(id);
    });

    const app = document.createElement('div');
    app.className = 'app';
    app.dataset.pane = 'beside';
    Object.defineProperty(app, 'clientWidth', { value: 1400, configurable: true });
    app.getBoundingClientRect = () => rect(0, 1400);

    const sidebar = document.createElement('aside');
    sidebar.className = 'sidebar';
    sidebar.getBoundingClientRect = () => rect(0, 260);

    const doc = document.createElement('aside');
    doc.className = 'document-pane';
    let docOpen = false;
    doc.getBoundingClientRect = () => (docOpen ? rect(980, 420) : rect(1400, 0));

    app.append(sidebar, doc);
    document.body.append(app);

    const realComputed = window.getComputedStyle.bind(window);
    vi.spyOn(window, 'getComputedStyle').mockImplementation((element) => {
      const style = realComputed(element);
      if (element === app) {
        return new Proxy(style, {
          get(target, prop) {
            if (prop === 'gridTemplateColumns') {
              return docOpen ? '260px 1px 718px 1px 420px' : '260px 1px 1139px 0px 0px';
            }
            const value = Reflect.get(target, prop, target);
            return typeof value === 'function' ? value.bind(target) : value;
          },
        });
      }
      return style;
    });

    moving(() => {
      docOpen = true;
    });

    // Slide is active: one RAF queued, temporary style rule installed, pane marked sliding.
    expect(frames.size).toBe(1);
    expect(doc.dataset.sliding).toBe('');
    expect(
      [...document.head.querySelectorAll('style')].some((style) =>
        style.textContent?.startsWith('.app { grid-template-columns:'),
      ),
    ).toBe(true);

    // Resizing mid-slide immediately settles it so responsive layout is never overridden.
    window.dispatchEvent(new Event('resize'));
    expect(frames.size).toBe(0);
    expect(doc.dataset.sliding).toBeUndefined();
    expect(doc.style.width).toBe('');
    expect(document.head.querySelectorAll('style')).toHaveLength(0);

    // Explicit settleLayoutMotion() cancels a subsequent slide even before `resize` fires.
    moving(() => {
      docOpen = false;
    });
    expect(frames.size).toBe(1);
    expect(doc.dataset.sliding).toBe('');
    settleLayoutMotion();
    expect(frames.size).toBe(0);
    expect(doc.dataset.sliding).toBeUndefined();
    expect(document.head.querySelectorAll('style')).toHaveLength(0);
  });
});
