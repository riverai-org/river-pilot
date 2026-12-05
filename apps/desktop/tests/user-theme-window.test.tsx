// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import {
  applyPalette,
  choosePalette,
  currentPalette,
  palettes,
  userPalette,
} from '../src/colorTheme';
import { clearDebugErrors, debugErrors } from '../src/report';
import { ThemeFiles } from '../src/ThemeFiles';
import { ThemePicker } from '../src/ThemePicker';
import { THEME_VARIABLES } from '../src/userTheme';
import { refreshUserThemes, userThemes } from '../src/userThemes';

const native = vi.hoisted(() => ({ setEffects: vi.fn(), clearEffects: vi.fn() }));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => native,
  Effect: { Sidebar: 'sidebar' },
  EffectState: { FollowsWindowActiveState: 'followsWindowActiveState' },
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

const FOLDER = '/home/sam/.config/river-pilot/themes';
const dusk = {
  name: 'Dusk',
  light: { canvas: '#fbfaff', accent: '#5b3fc0' },
  dark: { canvas: 'rgb(23 20 31)', text: '#eeeaf6' },
};
/** Nothing in it is below the contrast bar. */
const scrim = { name: 'Scrim', dark: { overlay: '#000000aa' } };
const pane = { name: 'Pane', glass: true, dark: { canvas: '#101820' } };
const hostile = { name: 'Hostile', dark: { canvas: '#000; } body { display: none' } };

type Listed = { name: string } & ({ text: string } | { problem: string });
const text = (name: string, theme: unknown): Listed => ({ name, text: JSON.stringify(theme) });

/** The folder as the host lists it from now on. */
function folderHolds(...files: Listed[]) {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'user_themes') return { folder: FOLDER, files };
    return undefined;
  });
}

const root = document.documentElement;
const answered = () => new Promise((resolve) => setTimeout(resolve));
const inline = () =>
  Object.fromEntries(
    THEME_VARIABLES.map((name) => [name, root.style.getPropertyValue(`--${name}`)]).filter(
      ([, value]) => value,
    ),
  );

let container: HTMLDivElement;
let view: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  native.setEffects.mockResolvedValue(undefined);
  native.clearEffects.mockResolvedValue(undefined);
  root.dataset.theme = 'dark';
  folderHolds(text('dusk.json', dusk), text('pane.json', pane));
  await refreshUserThemes();
  container = document.createElement('div');
  document.body.append(container);
  view = createRoot(container);
});

afterEach(async () => {
  await act(async () => view.unmount());
  container.remove();
  folderHolds();
  await refreshUserThemes();
  applyPalette('river-pilot');
  await answered();
  clearDebugErrors();
  delete root.dataset.theme;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

test("a user's theme sets its colours for the mode showing, and River Pilot's show through the rest", async () => {
  choosePalette(userPalette('dusk.json'));
  expect(currentPalette()).toBe('user:dusk.json');
  expect(inline()).toEqual({ canvas: '#17141f', text: '#eeeaf6' });
  root.dataset.theme = 'light';
  await answered();
  // No dark value is left over the light ones.
  expect(inline()).toEqual({ canvas: '#fbfaff', accent: '#5b3fc0' });
});

test('a theme is solid unless its file asks for glass', async () => {
  // The window opened in Mac, on glass.
  await answered();
  expect('vibrancy' in root.dataset).toBe(true);
  applyPalette(userPalette('dusk.json'));
  expect(root.hasAttribute('data-palette')).toBe(false);
  expect('vibrancy' in root.dataset).toBe(false);
  await answered();
  expect(native.clearEffects).toHaveBeenCalledOnce();

  applyPalette(userPalette('pane.json'));
  // The glass every theme shares, and no built-in theme's colours.
  expect(root.dataset.palette).toBe('user');
  await answered();
  expect(native.setEffects).toHaveBeenCalledTimes(2);
  expect('vibrancy' in root.dataset).toBe(true);
});

test('a built-in theme wears none of the colours the last theme set', () => {
  applyPalette(userPalette('dusk.json'));
  applyPalette('sakura');
  expect(inline()).toEqual({});
  expect(root.dataset.palette).toBe('sakura');
  applyPalette(userPalette('dusk.json'));
  applyPalette('river-pilot');
  expect(inline()).toEqual({});
  expect(root.hasAttribute('data-palette')).toBe(false);
});

test('the choice opens the next window before the folder is listed, and Mac replaces a file that has gone', async () => {
  choosePalette(userPalette('dusk.json'));
  // A new window: nothing listed yet, only what this one kept.
  vi.resetModules();
  const next = await import('../src/colorTheme');
  const store = await import('../src/userThemes');
  expect(store.userThemes().folder).toBe('');
  expect(next.currentPalette()).toBe('user:dusk.json');
  next.applyPalette(next.currentPalette());
  expect(inline()).toEqual({ canvas: '#17141f', text: '#eeeaf6' });

  folderHolds(text('pane.json', pane));
  await store.refreshUserThemes();
  expect(next.currentPalette()).toBe('mac');
  expect(root.dataset.palette).toBe('mac');
  expect(inline()).toEqual({});
  expect(debugErrors()).toEqual([]);

  // The window after that opens in Mac, not in the theme whose file went.
  vi.resetModules();
  expect((await import('../src/colorTheme')).currentPalette()).toBe('mac');
});

test('a file edited while it is chosen changes the window when the folder is listed again', async () => {
  choosePalette(userPalette('dusk.json'));
  folderHolds(text('dusk.json', { ...dusk, dark: { canvas: '#000000' } }));
  await refreshUserThemes();
  expect(inline()).toEqual({ canvas: '#000000' });
});

test('a file that is not a theme is listed with its reason and sets nothing', async () => {
  choosePalette(userPalette('hostile.json'));
  folderHolds(
    text('dusk.json', dusk),
    text('hostile.json', hostile),
    { name: 'half.json', text: '{ "name": ' },
    { name: 'huge.json', problem: 'too_large' },
  );
  await refreshUserThemes();
  expect(userThemes().themes.map(({ file }) => file)).toEqual(['dusk.json']);
  expect(userThemes().unreadable).toEqual([
    { file: 'hostile.json', problem: 'color', where: 'dark.canvas' },
    { file: 'half.json', problem: 'not_json' },
    { file: 'huge.json', problem: 'too_large' },
  ]);
  expect(currentPalette()).toBe('mac');
  expect(root.getAttribute('style') ?? '').toBe('');
  expect(document.querySelectorAll('style')).toHaveLength(0);
  expect(debugErrors()).toEqual([]);
});

test('a host that cannot list the folder is reported, and the themes it listed before stay', async () => {
  vi.mocked(invoke).mockRejectedValue(new Error('listing themes: permission denied'));
  await refreshUserThemes();
  expect(debugErrors().at(-1)).toContain('permission denied');
  expect(userThemes().themes).toHaveLength(2);
});

test("the picker shows the user's themes after the built-in ones, each in its own colours", async () => {
  await act(async () => view.render(<ThemePicker />));
  const tiles = [...container.querySelectorAll<HTMLButtonElement>('[role=radio]')];
  expect(tiles.slice(-2).map((tile) => tile.textContent)).toEqual(['Dusk', 'Pane']);
  expect(tiles).toHaveLength(palettes.length + 2);
  const swatch = tiles.at(-2)!.querySelector<SVGElement>('.theme-swatch')!;
  expect(swatch.style.getPropertyValue('--canvas')).toBe('#17141f');
  expect(swatch.hasAttribute('data-palette')).toBe(false);

  await act(async () => tiles.at(-2)!.click());
  expect(tiles.map((tile) => tile.getAttribute('aria-checked') === 'true')).toEqual([
    ...Array<boolean>(palettes.length).fill(false),
    true,
    false,
  ]);
  expect(localStorage.getItem('river-pilot-palette')).toBe('user:dusk.json');

  // Its file goes: the tile goes with it and Mac is the choice.
  folderHolds(text('pane.json', pane));
  await act(async () => refreshUserThemes());
  const left = [...container.querySelectorAll('[role=radio]')];
  expect(left.map((tile) => tile.textContent).at(-1)).toBe('Pane');
  expect(left).toHaveLength(palettes.length + 1);
  expect(left[0].getAttribute('aria-checked')).toBe('true');
});

test('Appearance names the folder, the files that are not themes and the faint pairs, and reads the folder again on focus', async () => {
  folderHolds(
    text('fog.json', { name: 'Fog', dark: { subtle: '#555555' } }),
    text('scrim.json', scrim),
    { name: 'half.json', text: '{' },
  );
  await act(async () => view.render(<ThemeFiles />));
  const lines = () => [...container.querySelectorAll('li')].map((line) => line.textContent);
  expect(container.querySelector('code')?.textContent).toBe(FOLDER);
  expect(lines()).toHaveLength(2);
  expect(lines()[0]).toContain('Fog');
  expect(lines()[0]).toContain('subtle on canvas is 2.29:1 and needs 4.5:1');
  expect(lines()[1]).toContain('half.json');
  // Fog is faint and still a theme.
  expect(userThemes().themes.map(({ name }) => name)).toEqual(['Fog', 'Scrim']);

  folderHolds(text('scrim.json', scrim));
  await act(async () => {
    window.dispatchEvent(new Event('focus'));
    await answered();
  });
  expect(lines()).toEqual([]);
});
