// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { applyPalette, palettes, type Palette } from '../src/colorTheme';
import { ThemePicker } from '../src/ThemePicker';

const sheets = ['style.css', 'themes.css'].map((file) =>
  readFileSync(`${import.meta.dirname}/../src/${file}`, 'utf8'),
);
const variables = [...new Set(sheets.join('').match(/--[\w-]+(?=:)/g))];
const modes = ['light', 'dark'];
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  for (const css of sheets) {
    const sheet = document.createElement('style');
    sheet.textContent = css;
    document.head.append(sheet);
  }
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () => root.render(<ThemePicker />));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.head.replaceChildren();
  delete document.documentElement.dataset.palette;
  delete document.documentElement.dataset.theme;
  vi.unstubAllGlobals();
});

function wear(palette: Palette, mode: string) {
  applyPalette(palette);
  document.documentElement.dataset.theme = mode;
}

// Each element's computed style is read once, for all its variables, rather
// than copied again for each.
const colours = (element: Element) => {
  const style = getComputedStyle(element);
  return Object.fromEntries(variables.map((name) => [name, style.getPropertyValue(name)]));
};

// Each mode and theme the window wears is a case of its own: reading every
// variable of every tile is jsdom's slowest work, and one case does a twelfth
// of it.
test.each(modes.flatMap((mode) => palettes.map(({ id }) => [mode, id] as const)))(
  'a tile shows its own theme in a %s window wearing %s',
  (mode, worn) => {
    const swatches = [...container.querySelectorAll<SVGElement>('[role=radio] .theme-swatch')];
    expect(swatches.map((swatch) => swatch.dataset.palette)).toEqual(palettes.map(({ id }) => id));
    const themes = new Map(
      palettes.map(({ id }) => {
        wear(id, mode);
        return [id, colours(document.documentElement)] as const;
      }),
    );
    // The comparison below means nothing unless the themes differ.
    expect(new Set([...themes.values()].map((theme) => JSON.stringify(theme))).size).toBe(
      palettes.length,
    );
    wear(worn, mode);
    const drifted: string[] = [];
    for (const swatch of swatches) {
      const own = colours(swatch);
      const theme = themes.get(swatch.dataset.palette as Palette)!;
      for (const name of variables)
        if (own[name] !== theme[name]) drifted.push(`${swatch.dataset.palette}: ${name}`);
    }
    expect(drifted).toEqual([]);
  },
);
