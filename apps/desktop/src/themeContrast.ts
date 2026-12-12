/**
 * The contrast contract every theme is measured against: text 4.5:1 on what
 * it is drawn on, and the edge of a control 3:1. `tests/theme-contrast.test.ts`
 * holds the built-in themes to it; Settings measures a user's theme with the
 * same pairs and the same maths.
 */

export type ThemeModeName = 'light' | 'dark';

/** A theme's colours in one mode: variable name without the dashes, to hex. */
export type ThemeValues = Record<string, string>;

/** A pair below its bar. */
export interface FaintPair {
  ink: string;
  ground: string;
  /** The variables the two colours come from. */
  from: string[];
  /** To two places. */
  ratio: number;
  needs: number;
}

export const TEXT_CONTRAST = 4.5;
export const CONTROL_CONTRAST = 3;

/** Red, green and blue of `#rgb` or `#rrggbb`; an alpha is ignored. */
export function rgb(hex: string): number[] {
  const digits = hex.replace('#', '');
  const full = digits.length <= 4 ? [...digits].map((digit) => digit + digit).join('') : digits;
  return [0, 2, 4].map((at) => parseInt(full.slice(at, at + 2), 16));
}

function luminance(color: number[]) {
  const [r, g, b] = color.map((channel) => {
    const value = channel / 255;
    return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG 2 contrast ratio. */
export function contrast(a: number[], b: number[]) {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + 0.05) / (dark + 0.05);
}

const mix = (a: number[], share: number, b: number[]) =>
  a.map((channel, at) => channel * share + b[at] * (1 - share));

/** Not a variable: a ground the window mixes. */
const SELECTED_THREAD = 'the selected thread';
const surfaces = ['canvas', 'sidebar', 'panel', 'surface', 'hover', 'selected'];
const syntax = ['keyword', 'string', 'literal', 'name', 'invalid', 'tag'];

/** The pairs below `needs`, each given as its ink and the ground it is drawn on. */
function below(values: ThemeValues, pairs: [string, string][], needs: number): FaintPair[] {
  return pairs
    .map(([ink, ground]) => {
      // style.css tints the selected thread from --unread in light.
      const tinted = ground === SELECTED_THREAD;
      const under = tinted
        ? mix(rgb(values.unread), 0.12, rgb(values.canvas))
        : rgb(values[ground]);
      return {
        ink,
        ground,
        from: [ink, ...(tinted ? ['unread', 'canvas'] : [ground])],
        ratio: Math.round(contrast(rgb(values[ink]), under) * 100) / 100,
        needs,
      };
    })
    .filter(({ ratio }) => ratio < needs);
}

/** Every text pair the window draws in `mode` that is below 4.5:1. */
export function unreadableText(values: ThemeValues, mode: ThemeModeName): FaintPair[] {
  const pairs: [string, string][] = [];
  for (const text of ['text', 'muted', 'subtle'])
    for (const surface of surfaces) pairs.push([text, surface]);
  if (mode === 'light') for (const text of ['text', 'muted']) pairs.push([text, SELECTED_THREAD]);
  for (const surface of ['canvas', 'sidebar', 'panel', 'surface'])
    pairs.push(['accent', surface], ['unread', surface]);
  pairs.push(
    ['accent-ink', 'accent'],
    ['accent-ink', 'accent-hover'],
    ['selection-text', 'selection-bg'],
  );
  for (const state of ['error', 'warning', 'success'])
    for (const surface of ['canvas', 'sidebar', 'surface', `${state}-bg`])
      pairs.push([state, surface]);
  for (const token of syntax)
    for (const surface of ['canvas', 'panel', 'surface']) pairs.push([`syntax-${token}`, surface]);
  return below(values, pairs, TEXT_CONTRAST);
}

/** Each ground a button's or a field's edge sits on at below 3:1. */
export function faintControls(values: ThemeValues): FaintPair[] {
  return below(
    values,
    ['canvas', 'sidebar', 'panel', 'surface'].map((ground) => ['control', ground]),
    CONTROL_CONTRAST,
  );
}

const PLAN_BUILD_LIGHT_INK = '#ffffff';
const PLAN_BUILD_DARK_INK = '#181818';

/**
 * Rest fill, hover fill, and foreground ink for `.plan-build` given a custom theme's
 * opaque `--warning` hex colour. Guarantees >= 4.5:1 contrast at rest and hover (with
 * hover contrast >= rest) whether the theme supplies a dark amber, bright yellow, or
 * mid-luminance warning colour.
 */
export function planBuildColors(
  warning: string,
  mode: ThemeModeName,
): { bg: string; hover: string; ink: string } {
  const fill = rgb(warning);
  const whiteRatio = contrast(rgb(PLAN_BUILD_LIGHT_INK), fill);
  const darkRatio = contrast(rgb(PLAN_BUILD_DARK_INK), fill);
  if (whiteRatio >= TEXT_CONTRAST) {
    return {
      bg: warning,
      hover: `color-mix(in srgb, ${warning} 85%, black)`,
      ink: PLAN_BUILD_LIGHT_INK,
    };
  }
  if (darkRatio >= TEXT_CONTRAST) {
    return {
      bg: warning,
      hover: `color-mix(in srgb, ${warning} 85%, white)`,
      ink: PLAN_BUILD_DARK_INK,
    };
  }
  // Mid-luminance band where neither ink reaches 4.5:1 on the raw warning colour:
  // darken locally in light mode for white ink, or lighten in dark mode for dark ink.
  if (mode === 'light') {
    return {
      bg: `color-mix(in srgb, ${warning} 85%, black)`,
      hover: `color-mix(in srgb, ${warning} 72%, black)`,
      ink: PLAN_BUILD_LIGHT_INK,
    };
  }
  return {
    bg: `color-mix(in srgb, ${warning} 78%, white)`,
    hover: `color-mix(in srgb, ${warning} 65%, white)`,
    ink: PLAN_BUILD_DARK_INK,
  };
}
