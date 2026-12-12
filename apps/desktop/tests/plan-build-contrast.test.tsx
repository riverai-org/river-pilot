// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { invoke } from '@tauri-apps/api/core';
import { afterAll, afterEach, beforeAll, describe, expect, test, vi } from 'vitest';
import { applyPalette, palettes, userPalette } from '../src/colorTheme';
import {
  contrast,
  faintControls,
  planBuildColors,
  rgb,
  TEXT_CONTRAST,
  unreadableText,
} from '../src/themeContrast';
import { RIVER_PILOT_VALUES } from '../src/userTheme';
import { refreshUserThemes } from '../src/userThemes';

/**
 * `.plan-build` paints a `.primary` button from `--warning` rather than `--accent`.
 * Built-in light palettes pair white ink with a locally darkened `--warning` fill;
 * dark mode keeps dark ink so custom dark themes with white `--accent-ink` stay readable;
 * custom user themes that override `--warning` derive contrast-safe `--plan-build-*`
 * variables in `colorTheme.ts` so bright light warnings (e.g. `#ffd21e`), dark warnings,
 * and mid-luminance warnings all meet >= 4.5:1 at rest and hover.
 */

const native = vi.hoisted(() => ({ setEffects: vi.fn(), clearEffects: vi.fn() }));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => native,
  Effect: { Sidebar: 'sidebar' },
  EffectState: { FollowsWindowActiveState: 'followsWindowActiveState' },
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

function loadCss(filePath: string): string {
  const dir = dirname(filePath);
  return readFileSync(filePath, 'utf8').replace(/^@import\s+['"]([^'"]+)['"];\n?/gm, (_, rel) =>
    loadCss(resolve(dir, rel)),
  );
}

const srcDir = resolve(import.meta.dirname, '../src');
const stylesheets = ['style.css', 'themes.css', 'sortie.css']
  .map((file) => loadCss(resolve(srcDir, file)))
  .join('\n')
  .replace(/:hover(?![\w-])/g, '.__hover');

let styleElement: HTMLStyleElement;
const answered = () => new Promise((done) => setTimeout(done));

beforeAll(() => {
  native.setEffects.mockResolvedValue(undefined);
  native.clearEffects.mockResolvedValue(undefined);
  styleElement = document.createElement('style');
  styleElement.textContent = stylesheets;
  document.head.append(styleElement);
  document.body.innerHTML = `
    <div class="workspace-document-actions" data-view-actions="shown">
      <div class="document-view-actions" data-view-actions="shown">
        <button type="button" class="primary plan-build">Build</button>
      </div>
    </div>`;
});

afterEach(async () => {
  vi.mocked(invoke).mockResolvedValue({ folder: '/themes', files: [] });
  await refreshUserThemes();
  applyPalette('river-pilot');
  delete document.documentElement.dataset.theme;
  await answered();
});

afterAll(() => {
  styleElement.remove();
  document.body.innerHTML = '';
  delete document.documentElement.dataset.palette;
  delete document.documentElement.dataset.theme;
  vi.resetAllMocks();
});

function wearBuiltIn(palette: (typeof palettes)[number]['id'], mode: 'light' | 'dark') {
  document.documentElement.dataset.theme = mode;
  applyPalette(palette);
}

async function wearCustomTheme(
  file: string,
  themeJson: Record<string, unknown>,
  mode: 'light' | 'dark',
) {
  document.documentElement.dataset.theme = mode;
  vi.mocked(invoke).mockResolvedValue({
    folder: '/themes',
    files: [{ name: file, text: JSON.stringify(themeJson) }],
  });
  await refreshUserThemes();
  applyPalette(userPalette(file));
}

function splitTopLevelComma(input: string): [string, string] | null {
  let depth = 0;
  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (ch === '(') depth += 1;
    else if (ch === ')') depth -= 1;
    else if (ch === ',' && depth === 0) {
      return [input.slice(0, i).trim(), input.slice(i + 1).trim()];
    }
  }
  return null;
}

function resolveColor(value: string, style: CSSStyleDeclaration, depth = 0): number[] {
  if (depth > 8) throw new Error(`cyclic CSS color value: ${value}`);
  const trimmed = value.trim();
  if (trimmed.startsWith('var(') && trimmed.endsWith(')')) {
    const inner = trimmed.slice(4, -1).trim();
    const parts = splitTopLevelComma(inner);
    const name = parts ? parts[0] : inner;
    const fallback = parts ? parts[1] : undefined;
    const resolved = style.getPropertyValue(name).trim();
    if (resolved) return resolveColor(resolved, style, depth + 1);
    if (fallback !== undefined) return resolveColor(fallback, style, depth + 1);
    throw new Error(`unresolved variable ${name}`);
  }
  const mixMatch = /^color-mix\(\s*in srgb\s*,\s*([^,]+?)\s+([\d.]+)%\s*,\s*(.+?)\s*\)$/.exec(
    trimmed,
  );
  if (mixMatch) {
    const first = resolveColor(mixMatch[1], style, depth + 1);
    const share = Number(mixMatch[2]) / 100;
    const second = resolveColor(mixMatch[3], style, depth + 1);
    return first.map((channel, index) => channel * share + second[index] * (1 - share));
  }
  if (trimmed === 'white') return [255, 255, 255];
  if (trimmed === 'black') return [0, 0, 0];
  const rgbMatch = /^rgb\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)\s*\)$/.exec(trimmed);
  if (rgbMatch) return rgbMatch.slice(1, 4).map(Number);
  if (/^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i.test(trimmed)) return rgb(trimmed);
  throw new Error(`unsupported CSS color value: ${trimmed}`);
}

function measureBuildButton() {
  const button = document.querySelector<HTMLButtonElement>('button.primary.plan-build')!;
  const restStyle = getComputedStyle(button);
  const restInk = resolveColor(restStyle.color, restStyle);
  const restBg = resolveColor(restStyle.background || restStyle.backgroundColor, restStyle);

  let hoverInk: number[];
  let hoverBg: number[];
  button.classList.add('__hover');
  try {
    const hoverStyle = getComputedStyle(button);
    hoverInk = resolveColor(hoverStyle.color, hoverStyle);
    hoverBg = resolveColor(hoverStyle.background || hoverStyle.backgroundColor, hoverStyle);
  } finally {
    button.classList.remove('__hover');
  }

  return {
    restInk,
    restBg,
    hoverInk,
    hoverBg,
    restRatio: contrast(restInk, restBg),
    hoverRatio: contrast(hoverInk, hoverBg),
  };
}

const cases = palettes.flatMap(({ id }) =>
  (['light', 'dark'] as const).map((mode) => [id, mode] as const),
);

describe('.plan-build button contrast', () => {
  test.each(cases)(
    'in %s %s meets 4.5:1 contrast at rest and hover with mode-appropriate ink',
    (palette, mode) => {
      wearBuiltIn(palette, mode);
      const { restInk, restBg, hoverInk, hoverBg, restRatio, hoverRatio } = measureBuildButton();

      expect(hoverInk).toEqual(restInk);
      expect(hoverBg).not.toEqual(restBg);
      if (mode === 'light') {
        expect(restInk).toEqual([255, 255, 255]);
      } else {
        expect(restInk).toEqual(rgb('#181818'));
      }

      expect(restRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
      expect(hoverRatio).toBeGreaterThanOrEqual(restRatio);
      expect(hoverRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
    },
  );

  test('in a valid custom dark theme with white --accent-ink keeps dark ink and high contrast', async () => {
    const dark = {
      canvas: '#000000',
      sidebar: '#000000',
      panel: '#000000',
      surface: '#000000',
      hover: '#000000',
      selected: '#000000',
      accent: '#767676',
      'accent-hover': '#767676',
      'accent-ink': '#ffffff',
    };
    const merged = { ...RIVER_PILOT_VALUES.dark, ...dark };
    expect(unreadableText(merged, 'dark')).toEqual([]);
    expect(faintControls(merged)).toEqual([]);

    await wearCustomTheme('dark-accent.json', { name: 'Dark Accent', dark }, 'dark');
    const { restInk, hoverInk, restRatio, hoverRatio } = measureBuildButton();
    expect(restInk).toEqual(rgb('#181818'));
    expect(hoverInk).toEqual(rgb('#181818'));
    expect(restRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
    expect(hoverRatio).toBeGreaterThanOrEqual(restRatio);
  });

  test('in a custom light theme with bright warning (#ffd21e) preserves dark ink and high contrast', async () => {
    await wearCustomTheme(
      'bright-light.json',
      { name: 'Bright Warning', light: { warning: '#ffd21e' } },
      'light',
    );
    const { restInk, hoverInk, restBg, hoverBg, restRatio, hoverRatio } = measureBuildButton();
    expect(restInk).toEqual(rgb('#181818'));
    expect(hoverInk).toEqual(rgb('#181818'));
    expect(restBg).toEqual(rgb('#ffd21e'));
    expect(hoverBg).not.toEqual(restBg);
    expect(restRatio).toBeGreaterThanOrEqual(12);
    expect(hoverRatio).toBeGreaterThanOrEqual(restRatio);

    // Switching back to a built-in palette clears derived --plan-build-* variables.
    wearBuiltIn('clearwater', 'light');
    expect(document.documentElement.style.getPropertyValue('--plan-build-bg')).toBe('');
    expect(document.documentElement.style.getPropertyValue('--plan-build-hover')).toBe('');
    expect(document.documentElement.style.getPropertyValue('--plan-build-ink')).toBe('');
    expect(measureBuildButton().restInk).toEqual([255, 255, 255]);
  });

  test('switching light/dark mode on a custom theme updates or clears --plan-build-* variables', async () => {
    await wearCustomTheme(
      'mode-flip.json',
      { name: 'Mode Flip', light: { warning: '#ffd21e' }, dark: { canvas: '#111111' } },
      'light',
    );
    expect(measureBuildButton().restInk).toEqual(rgb('#181818'));
    expect(measureBuildButton().restBg).toEqual(rgb('#ffd21e'));

    // Flipping to dark mode (which omits `warning`) clears the light override and falls back to River Pilot dark.
    document.documentElement.dataset.theme = 'dark';
    await answered();
    expect(document.documentElement.style.getPropertyValue('--plan-build-bg')).toBe('');
    const dark = measureBuildButton();
    expect(dark.restInk).toEqual(rgb('#181818'));
    expect(dark.restBg).toEqual(rgb(RIVER_PILOT_VALUES.dark.warning));
    expect(dark.restRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
  });

  test('in a custom light theme with dark amber warning uses white ink and >= 4.5:1 contrast', async () => {
    await wearCustomTheme(
      'dark-amber.json',
      {
        name: 'Dark Amber',
        light: {
          accent: '#e5e5e5',
          'accent-hover': '#d4d4d4',
          'accent-ink': '#111111',
          warning: '#8a4b00',
        },
      },
      'light',
    );
    const { restInk, hoverInk, restRatio, hoverRatio } = measureBuildButton();
    expect(restInk).toEqual([255, 255, 255]);
    expect(hoverInk).toEqual([255, 255, 255]);
    expect(restRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
    expect(hoverRatio).toBeGreaterThanOrEqual(restRatio);
  });

  test.each([
    ['#ffd21e', 'light'],
    ['#8a4b00', 'light'],
    ['#a37a31', 'light'],
    ['#808080', 'light'],
    ['#f00000', 'light'],
    ['#808080', 'dark'],
    ['#f00000', 'dark'],
    ['#7a5600', 'dark'],
    ['#dfbd7e', 'dark'],
  ] as const)(
    'custom theme warning %s in %s mode always meets >= 4.5:1 at rest and hover',
    async (warning, mode) => {
      await wearCustomTheme('probe.json', { name: 'Probe', [mode]: { warning } }, mode);
      const { restRatio, hoverRatio } = measureBuildButton();
      expect(restRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
      expect(hoverRatio).toBeGreaterThanOrEqual(restRatio);
      expect(hoverRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
    },
  );

  test('planBuildColors meets >= 4.5:1 across the sRGB gamut in light and dark modes', () => {
    const emptyStyle = document.createElement('div').style;
    for (let r = 0; r <= 255; r += 51) {
      for (let g = 0; g <= 255; g += 51) {
        for (let b = 0; b <= 255; b += 51) {
          const hex = `#${[r, g, b].map((v) => v.toString(16).padStart(2, '0')).join('')}`;
          for (const mode of ['light', 'dark'] as const) {
            const colors = planBuildColors(hex, mode);
            const ink = resolveColor(colors.ink, emptyStyle);
            const rest = resolveColor(colors.bg, emptyStyle);
            const hover = resolveColor(colors.hover, emptyStyle);
            const restRatio = contrast(ink, rest);
            const hoverRatio = contrast(ink, hover);
            expect(restRatio).toBeGreaterThanOrEqual(TEXT_CONTRAST);
            expect(hoverRatio).toBeGreaterThanOrEqual(restRatio - 1e-9);
          }
        }
      }
    }
  });
});
