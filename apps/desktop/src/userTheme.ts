import {
  faintControls,
  unreadableText,
  type FaintPair,
  type ThemeModeName,
  type ThemeValues,
} from './themeContrast';

/**
 * A user's theme file: a name, and for light and dark a map from colour
 * variable to colour. Nothing in a file reaches the window as written. A
 * variable is one of `THEME_VARIABLES`, and a colour is read here and written
 * back out as hex, so what the window sets is a string this module made.
 */

/** The variables a built-in theme sets in `themes.css`, and so the ones a file may. */
export const THEME_VARIABLES = [
  'canvas',
  'sidebar',
  'panel',
  'surface',
  'hover',
  'selected',
  'text',
  'muted',
  'subtle',
  'border',
  'control',
  'accent',
  'accent-hover',
  'accent-ink',
  'unread',
  'selection-bg',
  'selection-text',
  'error',
  'error-bg',
  'warning',
  'warning-bg',
  'success',
  'success-bg',
  'overlay',
  'syntax-keyword',
  'syntax-string',
  'syntax-literal',
  'syntax-name',
  'syntax-invalid',
  'syntax-tag',
] as const;

const variables = new Set<string>(THEME_VARIABLES);
/** The scrim over the window is the one colour drawn see-through. */
const SEE_THROUGH = 'overlay';

/**
 * River Pilot's own values for those variables, as `style.css` sets them. A theme
 * falls back to these for whatever it leaves out, and its contrast is
 * measured over them. `tests/user-theme.test.ts` holds them to the stylesheet.
 */
export const RIVER_PILOT_VALUES: Record<ThemeModeName, ThemeValues> = {
  light: {
    canvas: '#fafaf9',
    sidebar: '#f0f0ee',
    panel: '#f5f5f3',
    surface: '#f7f7f5',
    hover: '#e8e8e5',
    selected: '#e5e5e1',
    text: '#262626',
    muted: '#595c57',
    subtle: '#62645f',
    border: '#dcded9',
    control: '#878785',
    accent: '#303030',
    'accent-hover': '#171717',
    'accent-ink': '#ffffff',
    unread: '#2563eb',
    'selection-bg': '#c6dcff',
    'selection-text': '#142033',
    error: '#a04635',
    'error-bg': '#fff3ed',
    warning: '#a37a31',
    'warning-bg': '#fffcf0',
    success: '#3a7d44',
    'success-bg': '#e9f5ea',
    overlay: '#00000044',
    'syntax-keyword': '#cf222e',
    'syntax-string': '#0a3069',
    'syntax-literal': '#0550ae',
    'syntax-name': '#8250df',
    'syntax-invalid': '#cf222e',
    'syntax-tag': '#116329',
  },
  dark: {
    canvas: '#1c1c1c',
    sidebar: '#161616',
    panel: '#1a1a1a',
    surface: '#242424',
    hover: '#2c2c2c',
    selected: '#303030',
    text: '#e5e5e5',
    muted: '#ababab',
    subtle: '#949494',
    border: '#393939',
    control: '#707070',
    accent: '#e3e3e3',
    'accent-hover': '#ffffff',
    'accent-ink': '#181818',
    unread: '#6aa9ff',
    'selection-bg': '#28558a',
    'selection-text': '#ffffff',
    error: '#efac9b',
    'error-bg': '#35241f',
    warning: '#dfbd7e',
    'warning-bg': '#302a1d',
    success: '#7fc48a',
    'success-bg': '#1e2f22',
    overlay: '#000000c9',
    'syntax-keyword': '#ff7b72',
    'syntax-string': '#a5d6ff',
    'syntax-literal': '#79c0ff',
    'syntax-name': '#d2a8ff',
    'syntax-invalid': '#f85149',
    'syntax-tag': '#7ee787',
  },
};

export interface UserTheme {
  /** The file's name in the themes folder, which is what a saved choice names. */
  file: string;
  name: string;
  /** Drawn on glass like the built-in themes; solid unless the file says so. */
  glass: boolean;
  /** What the file sets in each mode, as hex. A mode it leaves out is empty. */
  light: ThemeValues;
  dark: ThemeValues;
}

/**
 * Why a file is not a theme. `too_large` and `unreadable` come from the host,
 * which could not hand over the text; the rest are found reading it.
 */
export type ThemeProblem =
  'too_large' | 'unreadable' | 'not_json' | 'shape' | 'unknown_key' | 'color' | 'empty';

export interface UnreadableTheme {
  file: string;
  problem: ThemeProblem;
  /** The colour at fault, as `dark.accent`: a mode and a variable, never file text. */
  where?: string;
}

export type ReadTheme = { theme: UserTheme } | { unreadable: UnreadableTheme };

const NAME_LIMIT = 40;
const NUMBER = String.raw`[+-]?(?:\d+\.?\d*|\.\d+)`;
const ALPHA = String.raw`(?:\s*[,/]\s*(${NUMBER}%?))?`;
const HEX = /^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
const RGB = new RegExp(
  String.raw`^rgba?\(\s*(${NUMBER})[\s,]+(${NUMBER})[\s,]+(${NUMBER})${ALPHA}\s*\)$`,
  'i',
);
const HSL = new RegExp(
  String.raw`^hsla?\(\s*(${NUMBER})(?:deg)?[\s,]+(${NUMBER})%[\s,]+(${NUMBER})%${ALPHA}\s*\)$`,
  'i',
);
const OKLCH = new RegExp(
  String.raw`^oklch\(\s*(${NUMBER}%?)\s+(${NUMBER})\s+(${NUMBER})(?:deg)?${ALPHA}\s*\)$`,
  'i',
);

const clamp = (value: number) => Math.min(1, Math.max(0, value));
/** `0.4` or `40%`, as a share of one. */
const share = (text: string) => clamp(text.endsWith('%') ? parseFloat(text) / 100 : Number(text));

function hslChannels(hue: number, saturation: number, lightness: number) {
  const chroma = saturation * Math.min(lightness, 1 - lightness);
  return [0, 8, 4].map((offset) => {
    const k = (offset + (((hue % 360) + 360) % 360) / 30) % 12;
    return lightness - chroma * Math.max(-1, Math.min(k - 3, 9 - k, 1));
  });
}

/** OKLCH to sRGB (Björn Ottosson's matrices). What sRGB cannot show is clipped to what it can. */
function oklchChannels(lightness: number, chroma: number, hue: number) {
  const a = chroma * Math.cos((hue * Math.PI) / 180);
  const b = chroma * Math.sin((hue * Math.PI) / 180);
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ].map((linear) =>
    linear <= 0.0031308 ? 12.92 * linear : 1.055 * Math.max(linear, 0) ** (1 / 2.4) - 0.055,
  );
}

/** Red, green, blue and alpha as shares of one, or nothing when `text` is not a colour read here. */
function channels(text: string): number[] | undefined {
  if (HEX.test(text)) {
    const digits = text.slice(1);
    const full = digits.length <= 4 ? [...digits].map((digit) => digit + digit).join('') : digits;
    return [0, 2, 4, 6].map((at) => parseInt(full.slice(at, at + 2) || 'ff', 16) / 255);
  }
  const rgb = RGB.exec(text);
  if (rgb)
    return [...rgb.slice(1, 4).map((channel) => Number(channel) / 255), share(rgb[4] ?? '1')];
  const hsl = HSL.exec(text);
  if (hsl)
    return [
      ...hslChannels(Number(hsl[1]), share(`${hsl[2]}%`), share(`${hsl[3]}%`)),
      share(hsl[4] ?? '1'),
    ];
  const oklch = OKLCH.exec(text);
  if (oklch)
    return [
      ...oklchChannels(share(oklch[1]), Math.max(0, Number(oklch[2])), Number(oklch[3])),
      share(oklch[4] ?? '1'),
    ];
  return undefined;
}

/**
 * `value` as `#rrggbb`, or `#rrggbbaa` when it is see-through; nothing when
 * it is not a hex, `rgb()`, `hsl()` or `oklch()` colour. Anything else a
 * stylesheet would take (`var()`, `url()`, a name, a second declaration) is
 * not a colour here.
 */
export function hexColor(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const read = channels(value.trim());
  if (!read) return undefined;
  const [red, green, blue, alpha] = read.map((channel) =>
    Math.round(clamp(channel) * 255)
      .toString(16)
      .padStart(2, '0'),
  );
  return `#${red}${green}${blue}${alpha === 'ff' ? '' : alpha}`;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/** Reads one file's text. A file that is not a theme comes back with the reason, never thrown. */
export function readUserTheme(file: string, text: string): ReadTheme {
  const fail = (problem: ThemeProblem, where?: string): ReadTheme => ({
    unreadable: { file, problem, ...(where && { where }) },
  });
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return fail('not_json');
  }
  if (!isRecord(parsed)) return fail('shape');
  const { name, glass = false, light = {}, dark = {}, ...unknown } = parsed;
  if (Object.keys(unknown).length > 0) return fail('unknown_key');
  if (typeof name !== 'string' || typeof glass !== 'boolean' || !isRecord(light) || !isRecord(dark))
    return fail('shape');
  const title = name.trim();
  if (title.length === 0 || title.length > NAME_LIMIT) return fail('shape');
  const theme: UserTheme = { file, name: title, glass, light: {}, dark: {} };
  for (const [mode, colors] of [
    ['light', light],
    ['dark', dark],
  ] as const)
    for (const [variable, value] of Object.entries(colors)) {
      if (!variables.has(variable)) return fail('unknown_key');
      const hex = hexColor(value);
      // Text and surfaces are opaque: a see-through one has no contrast to measure.
      if (!hex || (hex.length > 7 && variable !== SEE_THROUGH))
        return fail('color', `${mode}.${variable}`);
      theme[mode][variable] = hex;
    }
  if (Object.keys(theme.light).length + Object.keys(theme.dark).length === 0) return fail('empty');
  return { theme };
}

/** Every variable's value in `mode`: the theme's, over River Pilot's for what it leaves out. */
export function themeValues(theme: UserTheme, mode: ThemeModeName): ThemeValues {
  return { ...RIVER_PILOT_VALUES[mode], ...theme[mode] };
}

/**
 * The pairs below the contrast bar that `theme` has a hand in, by mode. A
 * mode with none is left out. A pair between two colours the theme leaves
 * alone is River Pilot's, not the theme's, and is not listed.
 */
export function faintPairs(theme: UserTheme): { mode: ThemeModeName; pairs: FaintPair[] }[] {
  return (['light', 'dark'] as const)
    .map((mode) => {
      const values = themeValues(theme, mode);
      const pairs = [...unreadableText(values, mode), ...faintControls(values)];
      return { mode, pairs: pairs.filter(({ from }) => from.some((name) => name in theme[mode])) };
    })
    .filter(({ pairs }) => pairs.length > 0);
}
