import type { CSSProperties, ReactNode } from 'react';
import { palettes } from './colorTheme';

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

/**
 * The window's frame in miniature: title bar, thread list and status bar. It is
 * drawn in the colours around it: the window's own, or a `.mode-swatch`'s.
 * `mirrored` puts the thread list on the right. The numbers are a drawing, not
 * a layout: nothing in here flexes.
 */
function Frame({ mirrored = false, children }: { mirrored?: boolean; children: ReactNode }) {
  const list = mirrored ? 94 : 0;
  return (
    <>
      <rect width="120" height="76" style={fill('canvas')} />
      <path d={`M0 0h120v9H0zM${list} 9h26v61h-26zM0 70h120v6H0z`} style={fill('sidebar')} />
      <path
        d={`M0 9h120v1H0zM${mirrored ? 93 : 26} 10h1v59h-1zM0 69h120v1H0z`}
        style={fill('border')}
      />
      <Type ink="text" x={48} y={3.5} width={24} />
      <rect x={list + 3} y="15" width="20" height="7" rx="2" style={fill('selected')} />
      <Type ink="text" x={list + 6} y={17.5} width={13} />
      <Type ink="muted" x={list + 6} y={26} width={15} />
      <Type ink="muted" x={list + 6} y={33} width={11} />
      {children}
    </>
  );
}

/** A reply and the message box, starting `x` from the left. */
function Chat({ x }: { x: number }) {
  return (
    <>
      <Type ink="text" x={x + 18} y={18} width={30} />
      <Type ink="muted" x={x + 18} y={26} width={58} />
      <Type ink="muted" x={x + 18} y={32} width={52} />
      <Type ink="muted" x={x + 18} y={38} width={44} />
      <rect className="composer-box" x={x + 17.5} y="52.5" width="60" height="12" rx="3" />
      <circle cx={x + 72} cy="58.5" r="2.5" style={fill('accent')} />
    </>
  );
}

function Swatch({ children }: { children: ReactNode }) {
  return (
    <svg viewBox="0 0 120 76" aria-hidden="true">
      <g className="choice-swatch">{children}</g>
    </svg>
  );
}

/** The window with its thread list on the left, or mirrored, on the right. */
export function ThreadListSwatch({ mirrored }: { mirrored: boolean }) {
  return (
    <Swatch>
      <Frame mirrored={mirrored}>
        <Chat x={mirrored ? 0 : 27} />
      </Frame>
    </Swatch>
  );
}

/** The workspace pane as tabs: a strip heads the conversation's place, and the open tab fills it. */
function TabsSwatch() {
  return (
    <Swatch>
      <Frame>
        <path d="M27 20h93v1H27z" style={fill('border')} />
        <Type ink="muted" x={31} y={14} width={15} />
        <rect x="49" y="12" width="22" height="7" rx="2" style={fill('hover')} />
        <Type ink="text" x={52} y={14.5} width={16} />
        <Type ink="muted" x={75} y={14} width={13} />
        <path className="type" d="M94 15.5h4M96 13.5v4" style={{ stroke: 'var(--muted)' }} />
        <Type ink="text" x={45} y={28} width={30} />
        <Type ink="muted" x={45} y={36} width={58} />
        <Type ink="muted" x={45} y={42} width={52} />
        <Type ink="muted" x={45} y={48} width={56} />
        <Type ink="muted" x={45} y={54} width={38} />
      </Frame>
    </Swatch>
  );
}

/** The workspace pane as a sidebar: the conversation keeps its place, the open tab beside it. */
function SidebarSwatch() {
  return (
    <Swatch>
      <Frame>
        <path d="M80 10h1v59h-1zM81 20h39v1H81z" style={fill('border')} />
        <rect x="57" y="15" width="19" height="8" rx="3" style={fill('selected')} />
        <Type ink="text" x={60} y={18} width={12} />
        <Type ink="muted" x={31} y={29} width={16} />
        <Type ink="text" x={31} y={35} width={42} />
        <Type ink="text" x={31} y={40} width={30} />
        <rect className="composer-box" x="30.5" y="52.5" width="46" height="12" rx="3" />
        <circle cx="71.5" cy="58.5" r="2.5" style={fill('accent')} />
        <rect x="84" y="12" width="18" height="7" rx="2" style={fill('hover')} />
        <Type ink="text" x={87} y={14.5} width={12} />
        <path className="type" d="M106 15.5h4M108 13.5v4" style={{ stroke: 'var(--muted)' }} />
        <Type ink="text" x={85} y={27} width={20} />
        <Type ink="muted" x={85} y={34} width={30} />
        <Type ink="muted" x={85} y={40} width={26} />
        <Type ink="muted" x={85} y={46} width={29} />
      </Frame>
    </Swatch>
  );
}

/** How the workspace pane starts: its tabs above the chat, or in a sidebar beside it. */
export function PaneStartSwatch({ start }: { start: 'takeover' | 'beside' }) {
  return start === 'takeover' ? <TabsSwatch /> : <SidebarSwatch />;
}

/** A reply's table: within the text column, or as wide as the chat. */
export function TableSwatch({ fullWidth }: { fullWidth: boolean }) {
  const left = fullWidth ? 32 : 45;
  const width = fullWidth ? 83 : 58;
  const columns = fullWidth ? 4 : 3;
  const column = width / columns;
  return (
    <Swatch>
      <Frame>
        <Type ink="text" x={45} y={16} width={30} />
        <Type ink="muted" x={45} y={23} width={58} />
        <rect className="table-edge" x={left} y="31" width={width} height="30" rx="2" />
        <path
          className="table-edge"
          d={
            `M${left} 38.5h${width}` +
            Array.from({ length: columns - 1 }, (_, i) => `M${left + column * (i + 1)} 31v30`).join(
              '',
            )
          }
        />
        {Array.from({ length: columns }, (_, i) =>
          [0, 1, 2, 3].map((row) => (
            <Type
              key={`${i}:${row}`}
              ink={row ? 'muted' : 'text'}
              x={left + column * i + 2.5}
              y={33.5 + row * 7 + (row ? 1 : 0)}
              width={column - 7}
            />
          )),
        )}
      </Frame>
    </Swatch>
  );
}

/**
 * The window in light, in dark, or half of each for the mode that follows the
 * system. Its colours are the plain light and dark of `.mode-swatch`, not the
 * theme's: a tile has to show the mode the window is not in.
 */
export function ModeSwatch({ mode }: { mode: 'light' | 'dark' | null }) {
  const half = (side: 'light' | 'dark', clip?: string) => (
    <g className="mode-swatch" data-mode={side} clipPath={clip}>
      <Frame>
        <Chat x={27} />
      </Frame>
    </g>
  );
  return (
    <svg viewBox="0 0 120 76" aria-hidden="true">
      <g className="choice-swatch">
        {mode ? (
          half(mode)
        ) : (
          <>
            {half('light')}
            {half('dark', 'inset(0 0 0 50%)')}
          </>
        )}
      </g>
    </svg>
  );
}

/**
 * One tile per answer to a setting, the window in miniature over the answer's
 * name, at the size of the built-in themes' tiles: as many columns as there are
 * of those, however few answers the setting has. `caption` names the
 * setting over its tiles, where its group's heading does not; it is inside the
 * setting, so a search for it shows the tiles. `choose` reports its own button.
 */
export function ChoiceTiles<Value>({
  label,
  caption = false,
  search,
  value,
  options,
  choose,
}: {
  label: string;
  caption?: boolean;
  /** What Settings search finds this by, beside the names on the tiles. */
  search: string;
  value: Value;
  options: readonly { value: Value; name: string; about: string; swatch: ReactNode }[];
  choose(value: Value): void;
}) {
  return (
    <div className="choice" data-search={search}>
      {caption && <span className="choice-caption">{label}</span>}
      <div
        className="theme-picker choice-tiles"
        role="radiogroup"
        aria-label={label}
        style={{ '--tiles': palettes.length } as CSSProperties}
      >
        {options.map((option) => (
          <button
            key={option.name}
            type="button"
            role="radio"
            aria-checked={option.value === value}
            className="theme-tile"
            title={option.about}
            onClick={() => choose(option.value)}
          >
            {option.swatch}
            <span>{option.name}</span>
          </button>
        ))}
      </div>
    </div>
  );
}
