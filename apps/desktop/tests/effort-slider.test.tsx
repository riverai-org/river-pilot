// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { EffortSlider } from '../src/EffortSlider';

const levels = ['low', 'medium', 'high', 'xhigh'];
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const choose = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function show(value: string, disabled = false) {
  await act(async () =>
    root.render(<EffortSlider levels={levels} value={value} disabled={disabled} choose={choose} />),
  );
}

const stops = () => [...container.querySelectorAll<HTMLButtonElement>('[role="radio"]')];

it('is a choice of one level, filled up to the one chosen, with the stops ahead marked', async () => {
  await show('medium');
  const group = container.querySelector('[role="radiogroup"]')!;
  expect(group.getAttribute('aria-label')).toBe('Reasoning effort');
  expect(stops().map((stop) => stop.textContent)).toEqual(['low', 'medium', 'high', 'Extra High']);
  expect(stops().map((stop) => stop.getAttribute('aria-checked'))).toEqual([
    'false',
    'true',
    'false',
    'false',
  ]);
  // Only the chosen stop takes the tab; the ones ahead show a dot.
  expect(stops().map((stop) => stop.tabIndex)).toEqual([-1, 0, -1, -1]);
  expect(stops().map((stop) => stop.classList.contains('ahead'))).toEqual([
    false,
    false,
    true,
    true,
  ]);
});

it('takes a click on a stop, and the arrows step one level, no further than the ends', async () => {
  await show('medium');
  await act(async () => stops()[3].click());
  expect(choose).toHaveBeenLastCalledWith('xhigh');
  const group = container.querySelector<HTMLElement>('[role="radiogroup"]')!;
  const key = (name: string) =>
    act(async () => {
      group.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true }));
    });
  await key('ArrowRight');
  expect(choose).toHaveBeenLastCalledWith('high');
  await key('ArrowLeft');
  expect(choose).toHaveBeenLastCalledWith('low');
  choose.mockClear();
  await show('low');
  await key('ArrowLeft');
  expect(choose).not.toHaveBeenCalled();
});

it('previews a drag without committing intermediate levels', async () => {
  const preview = vi.fn();
  await act(async () =>
    root.render(
      <EffortSlider
        levels={levels}
        value="high"
        disabled={false}
        choose={choose}
        preview={preview}
      />,
    ),
  );
  const track = container.querySelector<HTMLElement>('[role="radiogroup"]')!;
  track.getBoundingClientRect = () => new DOMRect(0, 0, 320, 20);
  track.hasPointerCapture = () => true;
  const move = (type: string, clientX: number) =>
    track.dispatchEvent(new MouseEvent(type, { bubbles: true, buttons: 1, clientX }));
  move('pointerdown', 10);
  move('pointermove', 110);
  expect(preview).toHaveBeenLastCalledWith('medium');
  expect(choose).not.toHaveBeenCalled();
  move('pointerup', 310);
  expect(choose).toHaveBeenCalledExactlyOnceWith('xhigh');
});

it('chooses nothing while disabled, or the level already chosen', async () => {
  await show('high', true);
  await act(async () => stops()[0].click());
  await show('high');
  await act(async () => stops()[2].click());
  expect(choose).not.toHaveBeenCalled();
});
