import { Effect, EffectState, getCurrentWindow } from '@tauri-apps/api/window';
import { wearSortie } from './sortie/wear';
import { planBuildColors } from './themeContrast';
import { THEME_VARIABLES } from './userTheme';
import { forgetUserTheme, keepUserTheme, onUserThemes, userTheme } from './userThemes';

/**
 * The theme setting. A theme is a palette: values for the colour variables in
 * `style.css`, in a light and a dark (`themes.css`). Older names that say
 * "theme" (`data-theme`, `river-pilot-theme`, `AppliedThemeMode`) mean the mode, light or
 * dark; the palette is what Settings calls Theme.
 */
export const palettes = [
  {
    id: 'mac',
    name: 'Mac',
    about: 'macOS greys and the system blue, on glass. The default.',
    glass: true,
  },
  { id: 'river-pilot', name: 'River Pilot', about: 'Graphite and ink, solid.', glass: false },
  {
    id: 'sakura',
    name: 'Sakura',
    about: 'Cherry blossom: pinks by day, pink on black by night.',
    glass: true,
  },
  {
    id: 'clearwater',
    name: 'Clearwater',
    about: 'One quiet ground, few lines, warps as a faint wash. Solid.',
    glass: false,
  },
  {
    id: 'sortie',
    name: 'Genesis',
    about: 'A launch console: amber, violet and signal green on black, ruled and squared. Solid.',
    glass: false,
  },
] as const;

export type Palette = (typeof palettes)[number]['id'];

/** A theme from the user's themes folder, by its file name. */
export type UserPalette = `user:${string}`;
/** What the picker chooses between: a built-in theme or one of the user's. */
export type ThemeChoice = Palette | UserPalette;

const USER = 'user:';
export const userPalette = (file: string): UserPalette => `${USER}${file}`;
const chosenUserTheme = (choice: string) =>
  choice.startsWith(USER) ? userTheme(choice.slice(USER.length)) : undefined;

const KEY = 'river-pilot-palette';

/** The saved choice, if it is a theme this window has: a built-in one, or a file still in the folder. */
export function savedPalette(): ThemeChoice | null {
  const saved = localStorage.getItem(KEY);
  if (saved && chosenUserTheme(saved)) return saved as UserPalette;
  return palettes.find((palette) => palette.id === saved)?.id ?? null;
}

/** The saved choice, or Mac: the theme a new install opens in, and the one a deleted file leaves. */
export function currentPalette(): ThemeChoice {
  return savedPalette() ?? 'mac';
}

/** The window's mode, as the root says it. */
const mode = () => (document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light');

let worn: ThemeChoice | undefined;
let watching = false;

const PLAN_BUILD_VARIABLES = ['plan-build-bg', 'plan-build-hover', 'plan-build-ink'] as const;

/**
 * A user's theme has no block in the stylesheet: its colours for the mode
 * showing are set on the root, each a variable from `THEME_VARIABLES` and a
 * hex `readUserTheme` wrote. What it leaves out stays River Pilot's. When a
 * user theme overrides `warning`, `.plan-build` gets contrast-safe ink and
 * hover colours derived from that warning colour so bright light warnings and
 * dark warnings stay readable.
 */
function wearColors(choice: ThemeChoice) {
  const { style } = document.documentElement;
  const activeMode = mode();
  const colors = chosenUserTheme(choice)?.[activeMode] ?? {};
  for (const variable of THEME_VARIABLES)
    if (variable in colors) style.setProperty(`--${variable}`, colors[variable]);
    else style.removeProperty(`--${variable}`);
  if ('warning' in colors) {
    const build = planBuildColors(colors.warning, activeMode);
    style.setProperty('--plan-build-bg', build.bg);
    style.setProperty('--plan-build-hover', build.hover);
    style.setProperty('--plan-build-ink', build.ink);
  } else {
    for (const variable of PLAN_BUILD_VARIABLES) style.removeProperty(`--${variable}`);
  }
}

/**
 * River Pilot is the stylesheet's own values, so it is the absence of the attribute.
 * `data-palette` names the built-in theme whose colours and rules apply, and
 * `data-glass` is set while the theme is drawn on glass: River Pilot and Clearwater
 * are solid. A user's theme is River Pilot with its own colours over it, and is on
 * glass only when its file asks: `data-palette='user'` then takes the glass
 * and no colours.
 */
export function applyPalette(palette: ThemeChoice) {
  const root = document.documentElement;
  const own = chosenUserTheme(palette);
  const glass = own ? own.glass : palettes.some((built) => built.id === palette && built.glass);
  const name = own ? (glass ? 'user' : undefined) : palette === 'river-pilot' ? undefined : palette;
  if (name) root.dataset.palette = name;
  else delete root.dataset.palette;
  if (glass) root.dataset.glass = '';
  else delete root.dataset.glass;
  worn = palette;
  wearColors(palette);
  wearSortie(palette === 'sortie');
  if (own && !watching) {
    watching = true;
    // The colours set on the root are one mode's, so the other mode needs its own.
    new MutationObserver(() => {
      if (worn) wearColors(worn);
    }).observe(root, { attributeFilter: ['data-theme'] });
  }
  void blurBehindWindow(glass);
}

// The folder was listed again: the chosen file may have changed, or gone.
onUserThemes(() => {
  const saved = localStorage.getItem(KEY) ?? '';
  const own = chosenUserTheme(saved);
  if (own) keepUserTheme(own);
  else if (saved.startsWith(USER)) forgetUserTheme();
  applyPalette(currentPalette());
});

let wanted = false;
let blurred = false;
let settled = Promise.resolve();

/**
 * A theme on glass lets the desktop show through the window's chrome. Only a
 * macOS window can blur what is behind it, and it says so by taking the
 * effect: `data-vibrancy` is set once it has. A browser, another platform or
 * an older shell refuses, and the chrome stays solid. A solid theme does not
 * ask, so it does not pay for a blur it does not show.
 */
function blurBehindWindow(on: boolean) {
  const root = document.documentElement;
  wanted = on;
  // Going solid does not wait for the window; going clear does.
  if (!on) delete root.dataset.vibrancy;
  // One at a time, so pointing across the themes leaves the window as the last one asked.
  settled = settled.then(async () => {
    if (on !== blurred)
      try {
        const window = getCurrentWindow();
        await (on
          ? window.setEffects({
              effects: [Effect.Sidebar],
              state: EffectState.FollowsWindowActiveState,
            })
          : window.clearEffects());
        blurred = on;
      } catch {
        // Nothing here can blur: the chrome stays solid.
      }
    if (wanted && blurred) root.dataset.vibrancy = '';
  });
  return settled;
}

export function choosePalette(palette: ThemeChoice) {
  localStorage.setItem(KEY, palette);
  const own = chosenUserTheme(palette);
  if (own) keepUserTheme(own);
  applyPalette(palette);
}
