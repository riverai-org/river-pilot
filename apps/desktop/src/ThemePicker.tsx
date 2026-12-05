import {
  useEffect,
  useReducer,
  useSyncExternalStore,
  type CSSProperties,
  type ReactNode,
} from 'react';
import {
  applyPalette,
  choosePalette,
  currentPalette,
  palettes,
  userPalette,
  type Palette,
  type ThemeChoice,
} from './colorTheme';
import type { ThemeValues } from './themeContrast';
import { useUserThemes } from './userThemes';

const fill = (token: string) => ({ fill: `var(--${token})` });

/** A line of text: one stroke. */
function Type({ ink, x, y, width }: { ink: string; x: number; y: number; width: number }) {
  return (
    <path
      className="type"
      d={`M${x + 1} ${y + 1}h${width - 2}`}
      style={{ stroke: `var(--${ink})` }}
    />
  );
}

/** A cherry blossom at the swatch's size: five petals round a centre. */
function Blossom({ x, y, size }: { x: number; y: number; size: number }) {
  return (
    <g transform={`translate(${x} ${y}) scale(${size})`}>
      {[0, 72, 144, 216, 288].map((turn) => (
        <ellipse
          key={turn}
          cy="-2.2"
          rx="1.5"
          ry="2.1"
          opacity="0.75"
          transform={`rotate(${turn})`}
        />
      ))}
      <circle r="0.9" />
    </g>
  );
}

/** A cell of the floor Sortie draws behind the conversation, at the swatch's size: a hexagon standing on a point. */
function Cell({ x, y, lit }: { x: number; y: number; lit?: number }) {
  return (
    <path
      className={lit ? 'lit' : undefined}
      d="M0-3.6 3.1-1.8v3.6L0 3.6-3.1 1.8v-3.6z"
      fillOpacity={lit}
      transform={`translate(${x} ${y})`}
    />
  );
}

/**
 * The window in miniature, painted with one theme's own colours whatever
 * theme the window wears: `.theme-swatch` starts from style.css's values and
 * `data-palette` lays the theme's over them, so the drawing cannot drift from
 * the theme. It shows what a theme changes: the chrome, a selected thread and
 * an unread one, a sent message, a reply, and the composer with its Send.
 *
 * A user's theme has no block to lay over them, so its swatch is handed its
 * colours for the mode showing, and keeps River Pilot's for the rest as the window
 * would.
 *
 * The numbers are a drawing, not a layout: nothing in here flexes.
 */
function ThemeSwatch({ palette, colors }: { palette?: Palette; colors?: ThemeValues }) {
  const own = colors && Object.fromEntries(Object.entries(colors).map(([k, v]) => [`--${k}`, v]));
  return (
    <svg viewBox="0 0 120 76" aria-hidden="true">
      <g className="theme-swatch" data-palette={palette} style={own as CSSProperties}>
        <rect width="120" height="76" style={fill('canvas')} />
        {/* Title bar, thread list and status bar share a ground. */}
        <path d="M0 0h120v9H0zM0 9h34v61H0zM0 70h120v6H0z" style={fill('sidebar')} />
        <path d="M0 9h120v1H0zM34 10h1v59h-1zM0 69h120v1H0z" style={fill('border')} />
        <Type ink="text" x={48} y={3.5} width={24} />

        <Type ink="muted" x={11} y={16} width={17} />
        <rect className="selected-thread" x="3" y="22" width="28" height="8" rx="2" />
        <rect className="selected-edge" x="3" y="22" width="1" height="8" />
        <Type ink="text" x={11} y={25} width={15} />
        <circle cx="7" cy="35" r="1.5" style={fill('unread')} />
        <Type ink="text" x={11} y={34} width={18} />
        <Type ink="muted" x={11} y={43} width={13} />

        <rect x="79" y="15" width="35" height="10" rx="3" style={fill('selected')} />
        <Type ink="text" x={84} y={19} width={22} />
        <Type ink="muted" x={42} y={31} width={20} />
        <Type ink="text" x={42} y={37} width={62} />
        <Type ink="text" x={42} y={42} width={44} />
        <rect className="composer-box" x="41.5" y="50.5" width="73" height="14" rx="3" />
        <Type ink="subtle" x={46} y={54} width={24} />
        <circle cx="108.5" cy="59.5" r="3" style={fill('accent')} />

        <Type ink="muted" x={4} y={72} width={22} />
        <g className="blossoms">
          <Blossom x={24} y={59} size={1.25} />
          <Blossom x={12} y={63} size={0.85} />
          <Blossom x={29} y={50} size={0.7} />
        </g>
        <g className="honeycomb">
          <Cell x={110.5} y={45.4} lit={0.45} />
          <Cell x={103.7} y={45.4} />
          <Cell x={107.1} y={39.5} lit={0.2} />
        </g>

        <circle cx="96" cy="73" r="1.2" style={fill('success')} />
        <Type ink="muted" x={99} y={72} width={16} />
      </g>
    </svg>
  );
}

function watchMode(changed: () => void) {
  const observer = new MutationObserver(changed);
  observer.observe(document.documentElement, { attributeFilter: ['data-theme'] });
  return () => observer.disconnect();
}
const windowMode = () => (document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light');

/**
 * One tile per theme, its swatch over its name, in Settings and in setup: the
 * built-in themes, then the user's own. Pointing at a tile or focusing it
 * shows that theme on the whole window; leaving puts the chosen one back.
 */
export function ThemePicker() {
  const [, redraw] = useReducer((count: number) => count + 1, 0);
  const { themes } = useUserThemes();
  const mode = useSyncExternalStore(watchMode, windowMode);
  // Read each time: a theme whose file has gone is no longer the choice.
  const chosen = currentPalette();
  useEffect(() => {
    const sync = () => {
      applyPalette(currentPalette());
      redraw();
    };
    window.addEventListener('storage', sync);
    return () => window.removeEventListener('storage', sync);
  }, []);
  // A preview left showing when Settings closes would look like a saved choice.
  useEffect(() => () => applyPalette(currentPalette()), []);
  const tile = (id: ThemeChoice, name: string, about: string, swatch: ReactNode) => (
    <button
      key={id}
      type="button"
      role="radio"
      aria-checked={chosen === id}
      className="theme-tile"
      title={about}
      onClick={() => {
        choosePalette(id);
        redraw();
      }}
      onPointerEnter={() => applyPalette(id)}
      onPointerLeave={() => applyPalette(chosen)}
      onFocus={() => applyPalette(id)}
      onBlur={() => applyPalette(chosen)}
    >
      {swatch}
      <span>{name}</span>
    </button>
  );
  return (
    <div className="theme-picker" role="radiogroup" aria-label="Theme">
      {palettes.map(({ id, name, about }) => tile(id, name, about, <ThemeSwatch palette={id} />))}
      {themes.map((theme) =>
        tile(userPalette(theme.file), theme.name, theme.file, <ThemeSwatch colors={theme[mode]} />),
      )}
    </div>
  );
}
