// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterAll, beforeAll, describe, expect, test } from 'vitest';
import { palettes } from '../src/colorTheme';
import { CONTROL_CONTRAST, contrast, rgb } from '../src/themeContrast';

const stylesheets = ['style.css', 'themes.css']
  .map((file) => readFileSync(`${import.meta.dirname}/../src/${file}`, 'utf8'))
  .join('\n');

let baseStyle: HTMLStyleElement;

beforeAll(() => {
  baseStyle = document.createElement('style');
  baseStyle.textContent = stylesheets;
  document.head.append(baseStyle);
  document.body.innerHTML = `
    <div class="app" data-left="shown" data-right="shown">
      <aside class="sidebar"></aside>
      <div class="splitter" aria-label="Resize sidebar"></div>
      <main class="conversation">
        <div class="thread-panes" data-split>
          <section class="thread-pane"></section>
          <div class="split-divider" tabindex="0"></div>
          <section class="thread-pane"></section>
        </div>
      </main>
      <div class="splitter" aria-label="Resize document pane"></div>
      <aside class="document-pane"></aside>
    </div>`;
});

afterAll(() => {
  baseStyle.remove();
  document.body.innerHTML = '';
  delete document.documentElement.dataset.palette;
  delete document.documentElement.dataset.theme;
});

function wear(palette: string, mode: 'light' | 'dark') {
  const root = document.documentElement;
  if (palette === 'river-pilot') delete root.dataset.palette;
  else root.dataset.palette = palette;
  root.dataset.theme = mode;
}

function token(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(`--${name}`).trim();
}

/** jsdom cascades `background` but leaves a `var()` in it unresolved. */
function paint(element: Element): string {
  const style = getComputedStyle(element);
  return style.background.replace(/^var\((--[\w-]+)\)$/, (_, name: string) =>
    style.getPropertyValue(name).trim(),
  );
}

const cases = palettes.flatMap(({ id }) =>
  (['light', 'dark'] as const).map((mode) => [id, mode] as const),
);

const clear = /^(transparent|rgba\(0, 0, 0, 0\))$/;

test.each(cases)(
  'in %s %s the lines between panes show while the pointer is on none of them',
  (palette, mode) => {
    wear(palette, mode);
    const canvas = token('canvas');
    const lines = [...document.querySelectorAll('.splitter, .split-divider')];
    expect(lines).toHaveLength(3);
    for (const line of lines) {
      const color = paint(line);
      // Clearwater keeps the thread list's edge for the pointer over the list.
      if (palette === 'clearwater' && line.getAttribute('aria-label') === 'Resize sidebar') {
        expect(color).toMatch(clear);
        continue;
      }
      expect(color).toMatch(/^(#|rgb|oklch)/);
      expect(color).not.toMatch(clear);
      expect(color).not.toBe(canvas);
    }
  },
);

test.each(cases)(
  'in %s %s dragging a pane separator uses neutral control grey in Clearwater and accent elsewhere',
  (palette, mode) => {
    wear(palette, mode);
    const expected = palette === 'clearwater' ? token('control') : token('accent');
    const lines = [...document.querySelectorAll<HTMLElement>('.splitter, .split-divider')];
    expect(lines).toHaveLength(3);
    for (const line of lines) {
      line.dataset.dragging = '';
      try {
        const color = paint(line);
        expect(color).toBe(expected);
        if (palette === 'clearwater') {
          expect(color).not.toBe(token('accent'));
          expect(contrast(rgb(color), rgb(token('canvas')))).toBeGreaterThanOrEqual(
            CONTROL_CONTRAST,
          );
          expect(contrast(rgb(color), rgb(token('border')))).toBeGreaterThanOrEqual(
            CONTROL_CONTRAST,
          );
          const channels = rgb(color);
          expect(Math.max(...channels) - Math.min(...channels)).toBeLessThan(20);
        }
      } finally {
        delete line.dataset.dragging;
      }
    }
  },
);

describe('hover, active, and focus-visible states', () => {
  let simStyle: HTMLStyleElement;

  beforeAll(() => {
    baseStyle.disabled = true;
    simStyle = document.createElement('style');
    simStyle.textContent = stylesheets
      .replace(/:hover(?![\w-])/g, '.__hover')
      .replace(/:active(?![\w-])/g, '.__active')
      .replace(/:focus-visible(?![\w-])/g, '.__focus-visible');
    document.head.append(simStyle);
  });

  afterAll(() => {
    simStyle.remove();
    baseStyle.disabled = false;
  });

  test.each(cases)(
    'in %s %s hovering, pressing, or focusing any pane separator uses neutral grey in Clearwater and accent elsewhere',
    (palette, mode) => {
      wear(palette, mode);
      const expected = palette === 'clearwater' ? token('control') : token('accent');
      const lines = [...document.querySelectorAll<HTMLElement>('.splitter, .split-divider')];
      expect(lines).toHaveLength(3);
      for (const state of ['__hover', '__active', '__focus-visible']) {
        for (const line of lines) {
          line.classList.add(state);
          try {
            const color = paint(line);
            expect(color).toBe(expected);
            if (palette === 'clearwater') {
              expect(color).not.toBe(token('accent'));
              expect(contrast(rgb(color), rgb(token('canvas')))).toBeGreaterThanOrEqual(
                CONTROL_CONTRAST,
              );
            }
          } finally {
            line.classList.remove(state);
          }
        }
      }
    },
  );

  test.each(['light', 'dark'] as const)(
    'in Clearwater %s hovering the sidebar reveals the border and hovering, focusing, or dragging the splitter wins with control grey',
    (mode) => {
      wear('clearwater', mode);
      const sidebar = document.querySelector<HTMLElement>('.sidebar')!;
      const left = document.querySelector<HTMLElement>('.splitter[aria-label="Resize sidebar"]')!;
      const border = token('border');
      const control = token('control');

      expect(paint(left)).toMatch(clear);

      sidebar.classList.add('__hover');
      try {
        expect(paint(left)).toBe(border);
        for (const state of ['__hover', '__active', '__focus-visible']) {
          left.classList.add(state);
          try {
            expect(paint(left)).toBe(control);
          } finally {
            left.classList.remove(state);
          }
        }
        left.dataset.dragging = '';
        try {
          expect(paint(left)).toBe(control);
        } finally {
          delete left.dataset.dragging;
        }
      } finally {
        sidebar.classList.remove('__hover');
      }
    },
  );
});
