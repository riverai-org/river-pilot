import {
  useEffect,
  useReducer,
  useState,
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
const themeStyle = (colors?: ThemeValues) =>
  colors &&
  (Object.fromEntries(Object.entries(colors).map(([k, v]) => [`--${k}`, v])) as CSSProperties);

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
function ThemeSwatch({
  palette,
  colors,
  children,
}: {
  palette?: Palette;
  colors?: ThemeValues;
  children?: ReactNode;
}) {
  return (
    <svg viewBox="0 0 120 76" aria-hidden="true">
      <g className="theme-swatch" data-palette={palette} style={themeStyle(colors)}>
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
        {children}

        <circle cx="96" cy="73" r="1.2" style={fill('success')} />
        <Type ink="muted" x={99} y={72} width={16} />
      </g>
    </svg>
  );
}

function TextPlaceholder() {
  return (
    <div className="toy-placeholder">
      <span />
      <span />
      <span />
      <span />
      <span />
      <span />
      <span />
    </div>
  );
}

const crew = [
  ['Ship', '#3', '16m'],
  ['Course', '#4', '13m'],
  ['Artwork', '#6', '9m'],
  ['Playtest', '', '7m'],
  ['Music', '#8', '2m'],
  ['Review', '', 'now'],
];

const icons = {
  panel: 'M2 3h12v10H2z M6 3v10',
  back: 'M10 4 6 8l4 4',
  next: 'M6 4l4 4-4 4',
  chief: 'M10 5a3 3 0 1 1-6 0 3 3 0 1 1 6 0M3 14v-1q0-3 4-3m5-1v5m-2.5-2.5h5',
  grid: 'M2 2h5v5H2zM9 2h5v5H9zM2 9h5v5H2zM9 9h5v5H9z',
  branch: 'M4 3v10m0-3q8 0 8-6M2 3h4M2 13h4M10 4h4',
  clock: 'M14 8A6 6 0 1 1 2 8a6 6 0 1 1 12 0M8 5v3l2 1',
  plus: 'M2 8h12M8 2v12',
  globe: 'M14 8A6 6 0 1 1 2 8a6 6 0 1 1 12 0M2 8h12M8 2Q2 8 8 14Q14 8 8 2',
  search: 'M11 6.5a4.5 4.5 0 1 1-9 0 4.5 4.5 0 1 1 9 0M10 10l4 4',
  expand: 'M10 3h3v3m0-3L9 7M6 13H3v-3m0 3 4-4',
  clip: 'M13 7l-5 5a3 3 0 0 1-4-4l5-5a2 2 0 0 1 3 3l-5 5',
};
function Icon({ name }: { name: keyof typeof icons }) {
  return (
    <svg viewBox="0 0 16 16" className="toy-icon">
      <path d={icons[name]} />
    </svg>
  );
}

/** The website’s Rapids toy, paused at the ship decision and painted with desktop tokens. */
function ThemePreview({
  id,
  name,
  colors,
}: {
  id: ThemeChoice;
  name: string;
  colors?: ThemeValues;
}) {
  return (
    <div
      className="theme-preview theme-swatch"
      data-palette={id}
      style={themeStyle(colors)}
      role="img"
      aria-label={`${name} theme preview`}
    >
      <div className="toy-window" aria-hidden="true">
        <div className="toy-bar">
          <span>
            <Icon name="panel" />
            <Icon name="back" />
            <Icon name="next" />
          </span>
          <strong>
            Staff : <Icon name="chief" /> Chief of Staff
          </strong>
          <span>
            ☀ ☾ ··· <Icon name="panel" />
          </span>
        </div>
        <div className="toy-side">
          <div className="toy-tools">
            <Icon name="chief" />
            <Icon name="grid" />
            <Icon name="branch" />
            <Icon name="clock" />
            <Icon name="plus" />
          </div>
          <div className="toy-search">Search threads…</div>
          <div className="toy-warp">
            <strong>
              ⌄ Staff <Icon name="plus" />
            </strong>
            <div className="toy-current">
              Chief of Staff <b className="toy-count">1</b>
            </div>
            <div>Janitor</div>
          </div>
          <div className="toy-warp">
            <strong>
              ⌄ Rapids <Icon name="plus" />
            </strong>
            <div>Captain: Rapids</div>
            {crew.map(([thread, pr, age]) => (
              <div className="toy-sub" key={thread}>
                {thread}
                <small>{pr}</small>
                <small>{age}</small>
              </div>
            ))}
          </div>
        </div>
        <div className="toy-thread">
          <div className="toy-report">
            Reported back: <strong>6 of 6</strong>
          </div>
          <div className="toy-done">✓ Review: all four pull requests</div>
          <TextPlaceholder />
          <div className="toy-card">
            <div className="toy-decision">
              <b className="toy-count">1</b> decision
            </div>
            <strong>Is Rapids ready to ship?</strong>
            <TextPlaceholder />
            <div className="toy-option">
              Ship it <small>Recommended</small>
            </div>
            <div className="toy-option">One more playtest</div>
            <div className="toy-actions">
              <b>Send</b> <span>Ignore</span>
              <span>Explain</span>
            </div>
          </div>
          <div className="toy-input">
            <div>
              <strong>kimi-3.1-pro</strong> high ⌄ <small>● MacBook Pro</small>
            </div>
            <div>
              Tell your agent what to do…
              <Icon name="clip" />
              <b>↑</b>
            </div>
          </div>
        </div>
        <div className="toy-browser">
          <div className="toy-tabs">
            ⓘ ☷{' '}
            <span>
              <Icon name="globe" /> Rapids
            </span>
            <Icon name="plus" />
            <Icon name="search" />
            <Icon name="expand" />
          </div>
          <div className="toy-address">
            <Icon name="back" />
            <Icon name="next" />
            <span>localhost:3000</span>
          </div>
          <div className="toy-shot" />
        </div>
        <div className="toy-foot">
          <span>
            <Icon name="branch" /> main ~/Code/rapids 8a4f21c9
          </span>
          <span>Running: 0 threads ● MacBook Pro</span>
        </div>
      </div>
    </div>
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
 * built-in themes, then the user's own. Setup previews in a sample window;
 * Settings previews on the window itself.
 */
export function ThemePicker({ sample = false }: { sample?: boolean }) {
  const [preview, setPreview] = useState<ThemeChoice>();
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
  useEffect(() => {
    if (!sample) return () => applyPalette(currentPalette());
  }, [sample]);
  const show = (id?: ThemeChoice) =>
    sample ? setPreview(id) : applyPalette(id ?? currentPalette());
  const displayed = preview ?? chosen;
  const custom = themes.find((theme) => userPalette(theme.file) === displayed);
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
      onPointerEnter={() => show(id)}
      onPointerLeave={() => show()}
      onFocus={() => show(id)}
      onBlur={() => show()}
    >
      {swatch}
      <span>{name}</span>
    </button>
  );
  return (
    <>
      {sample && (
        <ThemePreview
          id={displayed}
          name={custom?.name ?? palettes.find(({ id }) => id === displayed)?.name ?? 'River Pilot'}
          colors={custom?.[mode]}
        />
      )}
      <div className="theme-picker" role="radiogroup" aria-label="Theme">
        {palettes.map(({ id, name, about, swatch }) =>
          tile(id, name, about, <ThemeSwatch palette={id}>{swatch}</ThemeSwatch>),
        )}
        {themes.map((theme) =>
          tile(
            userPalette(theme.file),
            theme.name,
            theme.file,
            <ThemeSwatch colors={theme[mode]} />,
          ),
        )}
      </div>
    </>
  );
}
