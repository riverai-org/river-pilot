// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { palettes } from '../src/colorTheme';
import { SetupAppearance, SetupBack } from '../src/FirstRun';

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    setTheme: vi.fn(async () => {}),
    setEffects: vi.fn(async () => {}),
    clearEffects: vi.fn(async () => {}),
  }),
  Effect: { Sidebar: 'sidebar' },
  EffectState: { FollowsWindowActiveState: 'followsWindowActiveState' },
}));

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const next = vi.fn();
const back = vi.fn();
/** The way back the step offers the window, as its Back button would take it. */
let wayBack: (() => void) | undefined;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const stored = new Map<string, string>();
  const storage = {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => void stored.set(key, value),
    removeItem: (key: string) => void stored.delete(key),
  };
  vi.stubGlobal('localStorage', storage);
  vi.stubGlobal('sessionStorage', storage);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () =>
    root.render(
      <SetupBack value={(way) => (wayBack = way)}>
        <SetupAppearance next={next} back={back} />
      </SetupBack>,
    ),
  );
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete document.documentElement.dataset.palette;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const tiles = (label: string) => [
  ...container.querySelectorAll<HTMLButtonElement>(`[aria-label="${label}"] [role="radio"]`),
];
const button = (text: string) =>
  [...container.querySelectorAll('button')].find((each) => each.textContent === text)!;

it('offers the theme alone after Connect', async () => {
  expect(container.querySelector('[aria-current="step"]')!.textContent).toBe('Appearance');
  expect(tiles('Theme').map((tile) => tile.textContent)).toEqual(palettes.map(({ name }) => name));
  expect(container.querySelectorAll('[role="radiogroup"]')).toHaveLength(1);
});

it('previews hover and keyboard focus only inside the sample, then restores the selection', async () => {
  const preview = () => container.querySelector<HTMLElement>('.theme-preview')!.dataset.palette;
  const windowTheme = document.documentElement.dataset.palette;
  const [chosen, , other] = tiles('Theme');
  expect(preview()).toBe(palettes[0].id);
  await act(async () => other.dispatchEvent(new MouseEvent('pointerover', { bubbles: true })));
  expect(preview()).toBe(palettes[2].id);
  expect(document.documentElement.dataset.palette).toBe(windowTheme);
  expect(chosen.getAttribute('aria-checked')).toBe('true');
  await act(async () => other.dispatchEvent(new MouseEvent('pointerout', { bubbles: true })));
  expect(preview()).toBe(palettes[0].id);
  await act(async () => other.focus());
  expect(preview()).toBe(palettes[2].id);
  expect(document.documentElement.dataset.palette).toBe(windowTheme);
  expect(localStorage.getItem('river-pilot-palette')).toBeNull();
  await act(async () => other.click());
  await act(async () => other.blur());
  expect(preview()).toBe(palettes[2].id);
  expect(document.documentElement.dataset.palette).toBe(palettes[2].id);
});

it('applies a theme as it is chosen', async () => {
  const last = palettes.at(-1)!;
  await act(async () => tiles('Theme').at(-1)!.click());
  expect(localStorage.getItem('river-pilot-palette')).toBe(last.id);
  expect(tiles('Theme').at(-1)!.getAttribute('aria-checked')).toBe('true');
});

it('offers Back to Connect and continues to the next step', async () => {
  // The trail has no way back of its own.
  expect(container.querySelector('.setup-nav button')).toBeNull();
  wayBack!();
  expect(back).toHaveBeenCalledOnce();
  await act(async () => button('Continue').click());
  expect(next).toHaveBeenCalledOnce();
});
