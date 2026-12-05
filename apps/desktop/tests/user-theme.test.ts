import { readFileSync } from 'node:fs';
import { describe, expect, test } from 'vitest';
import {
  RIVER_PILOT_VALUES,
  THEME_VARIABLES,
  faintPairs,
  hexColor,
  readUserTheme,
  themeValues,
  type UserTheme,
} from '../src/userTheme';

const css = (file: string) =>
  `\n${readFileSync(new URL(`../src/${file}`, import.meta.url), 'utf8')}`;

/** `--name: value` pairs of the block whose first selector is exactly `selector`. */
function block(sheet: string, selector: string): Record<string, string> {
  const start = sheet.indexOf(`\n${selector},\n`);
  if (start < 0) throw new Error(`no block for ${selector}`);
  const body = sheet.slice(start, sheet.indexOf('\n}', start));
  return Object.fromEntries(
    [...body.matchAll(/^\s*--([\w-]+):\s*([^;]+);/gm)].map((match) => [match[1], match[2]]),
  );
}

const file = (theme: unknown) => readUserTheme('dusk.json', JSON.stringify(theme));
const theme = (source: unknown): UserTheme => {
  const read = file(source);
  if (!('theme' in read)) throw new Error(`not a theme: ${read.unreadable.problem}`);
  return read.theme;
};
const problem = (source: unknown) => {
  const read = file(source);
  return 'theme' in read ? undefined : read.unreadable;
};

describe('what a theme may set', () => {
  test('is what the built-in themes set', () => {
    const themes = css('themes.css');
    const set = new Set(
      [
        ...themes.matchAll(
          /\n:root\[data-palette='[\w-]+'\](?:\[data-theme='dark'\])?,\n[^{]*\{([^}]*)\}/g,
        ),
      ]
        .flatMap(([, body]) => [...body.matchAll(/--([\w-]+):/g)])
        .map(([, name]) => name),
    );
    expect([...set].sort()).toEqual([...THEME_VARIABLES].sort());
  });

  test("falls back to River Pilot's values as style.css has them", () => {
    const base = css('style.css');
    const light = block(base, ':root');
    const dark = { ...light, ...block(base, ":root[data-theme='dark']") };
    const own = (values: Record<string, string>) =>
      Object.fromEntries(THEME_VARIABLES.map((name) => [name, values[name]]));
    expect(RIVER_PILOT_VALUES.light).toEqual(own(light));
    expect(RIVER_PILOT_VALUES.dark).toEqual(own(dark));
  });
});

describe('a colour', () => {
  test.each([
    ['#abc', '#aabbcc'],
    ['#ABCDEF', '#abcdef'],
    ['  #17141f ', '#17141f'],
    ['#00000080', '#00000080'],
    ['#000f', '#000000'],
    ['rgb(255, 0, 128)', '#ff0080'],
    ['rgb(255 0 128 / 50%)', '#ff008080'],
    ['rgba(10, 20, 30, 0.5)', '#0a141e80'],
    ['rgb(300 -4 0)', '#ff0000'],
    ['hsl(0 100% 50%)', '#ff0000'],
    ['hsl(120deg, 100%, 25%)', '#008000'],
    ['hsl(210 50% 40%)', '#336699'],
    ['oklch(1 0 0)', '#ffffff'],
    ['oklch(0% 0 0)', '#000000'],
    ['oklch(0.628 0.2577 29.23)', '#ff0000'],
    ['OKLCH(62.8% 0.2577 29.23deg / 0.5)', '#ff000080'],
  ])('%s is %s', (written, hex) => {
    expect(hexColor(written)).toBe(hex);
  });

  test.each([
    'red',
    'transparent',
    'currentColor',
    'var(--accent)',
    'url(https://example.com/x.png)',
    '#12',
    '#12345',
    '#gggggg',
    '#fff; background: url(x)',
    '#fff}',
    '#fff} :root { --text: #000',
    '#fff /* note */',
    'rgb(1 2)',
    'rgb(1 2 3',
    'rgb(1 2 3) rgb(4 5 6)',
    'rgb(calc(1) 2 3)',
    'rgb(var(--r) 2 3)',
    'hsl(10 20 30)',
    'oklch(from red l c h)',
    'color-mix(in srgb, #fff, #000)',
    'expression(alert(1))',
    '\\23 fff',
    '',
    7,
    null,
    ['#fff'],
    { hex: '#fff' },
  ])('%j is not one', (written) => {
    expect(hexColor(written)).toBeUndefined();
  });
});

describe('a theme file', () => {
  test('is a name and the colours it sets, written back as hex', () => {
    expect(
      theme({
        name: ' Dusk ',
        dark: { canvas: 'rgb(23 20 31)', accent: '#B9A5FF', overlay: '#0008' },
        light: { canvas: 'hsl(252 100% 99%)' },
      }),
    ).toEqual({
      file: 'dusk.json',
      name: 'Dusk',
      glass: false,
      dark: { canvas: '#17141f', accent: '#b9a5ff', overlay: '#00000088' },
      light: { canvas: '#fbfaff' },
    });
    expect(theme({ name: 'Glass', glass: true, dark: { canvas: '#000' } }).glass).toBe(true);
  });

  test("a mode it leaves out is River Pilot's, and so is a colour it leaves out", () => {
    const dusk = theme({ name: 'Dusk', dark: { canvas: '#17141f' } });
    expect(themeValues(dusk, 'light')).toEqual(RIVER_PILOT_VALUES.light);
    expect(themeValues(dusk, 'dark')).toEqual({ ...RIVER_PILOT_VALUES.dark, canvas: '#17141f' });
  });

  test.each([
    ['text that is not JSON', '{ "name": "Dusk", ', 'not_json'],
    ['a list', '[]', 'shape'],
    ['a bare string', '"Dusk"', 'shape'],
    ['no name', { dark: { canvas: '#000' } }, 'shape'],
    ['an empty name', { name: '  ', dark: { canvas: '#000' } }, 'shape'],
    ['a name too long for a tile', { name: 'x'.repeat(41), dark: { canvas: '#000' } }, 'shape'],
    ['a name that is not text', { name: { toString: 1 }, dark: { canvas: '#000' } }, 'shape'],
    ['a mode that is not a map', { name: 'Dusk', dark: '#000' }, 'shape'],
    [
      'glass that is not yes or no',
      { name: 'Dusk', glass: 'true', dark: { canvas: '#000' } },
      'shape',
    ],
    ['no colours', { name: 'Dusk', light: {}, dark: {} }, 'empty'],
    [
      'a setting themes do not have',
      { name: 'Dusk', css: 'body{}', dark: { canvas: '#000' } },
      'unknown_key',
    ],
    [
      'a variable themes do not set',
      { name: 'Dusk', dark: { 'font-reading': '#000' } },
      'unknown_key',
    ],
    ['a variable written as CSS', { name: 'Dusk', dark: { '--canvas': '#000' } }, 'unknown_key'],
    [
      'a declaration as a variable',
      { name: 'Dusk', dark: { 'canvas: #000; --x': '#000' } },
      'unknown_key',
    ],
    ['a prototype key', '{"name":"Dusk","dark":{"__proto__":{"canvas":"#000"}}}', 'unknown_key'],
  ])('with %s is not a theme', (_what, source, reason) => {
    const read = readUserTheme(
      'dusk.json',
      typeof source === 'string' ? source : JSON.stringify(source),
    );
    expect(read).toEqual({ unreadable: { file: 'dusk.json', problem: reason } });
  });

  test('with a value that is not a colour says which colour, and nothing from the file', () => {
    expect(
      problem({ name: 'Dusk', light: { canvas: '#fff' }, dark: { accent: 'url(x)' } }),
    ).toEqual({
      file: 'dusk.json',
      problem: 'color',
      where: 'dark.accent',
    });
  });

  test('only the scrim may be see-through', () => {
    expect(problem({ name: 'Dusk', dark: { text: '#ffffff80' } })?.where).toBe('dark.text');
    expect(theme({ name: 'Dusk', dark: { overlay: '#00000080' } }).dark.overlay).toBe('#00000080');
  });
});

describe('contrast', () => {
  test('a theme that changes nothing River Pilot draws faintly reports nothing', () => {
    expect(faintPairs(theme({ name: 'Scrim', dark: { overlay: '#000000aa' } }))).toEqual([]);
  });

  test('a faint theme still reads as a theme, and says which pairs are below the bar', () => {
    const faint = theme({ name: 'Fog', dark: { subtle: '#555555', control: '#2a2a2a' } });
    const [dark, ...rest] = faintPairs(faint);
    expect(rest).toEqual([]);
    expect(dark.mode).toBe('dark');
    expect(dark.pairs).toContainEqual({
      ink: 'subtle',
      ground: 'canvas',
      from: ['subtle', 'canvas'],
      ratio: 2.29,
      needs: 4.5,
    });
    expect(dark.pairs).toContainEqual({
      ink: 'control',
      ground: 'canvas',
      from: ['control', 'canvas'],
      ratio: 1.19,
      needs: 3,
    });
    // Only what the theme made faint: the text it left alone is still River Pilot's.
    expect(new Set(dark.pairs.map(({ ink }) => ink))).toEqual(new Set(['subtle', 'control']));
  });

  test('measures the light a theme sets against the light it leaves alone', () => {
    const [light] = faintPairs(theme({ name: 'Glare', light: { text: '#bbbbbb' } }));
    expect(light.mode).toBe('light');
    expect(light.pairs.map(({ ground }) => ground)).toContain('the selected thread');
    expect(light.pairs.every(({ ink, needs }) => ink === 'text' && needs === 4.5)).toBe(true);
  });
});
