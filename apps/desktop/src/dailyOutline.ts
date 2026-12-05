import { pressed } from './keys';
import type { Config, DailyBlock, KeyAction } from './types';

/** A block with its nesting depth, in reading order. */
export interface Row {
  block: DailyBlock;
  depth: number;
}

/** Where a block goes: under a parent (none for the top level), after a sibling (none for first). */
export interface Place {
  under?: string;
  after?: string;
}

export function children(blocks: readonly DailyBlock[], parent?: string): DailyBlock[] {
  return blocks.filter((block) => block.parent === parent).sort((a, b) => a.position - b.position);
}

/** Every block in reading order: each followed by the blocks under it. */
export function rows(blocks: readonly DailyBlock[]): Row[] {
  const out: Row[] = [];
  const walk = (parent: string | undefined, depth: number) => {
    for (const block of children(blocks, parent)) {
      out.push({ block, depth });
      walk(block.id, depth + 1);
    }
  };
  walk(undefined, 0);
  return out;
}

/** The position that places a block at `place`, as the backend computes it. */
export function slot(blocks: readonly DailyBlock[], moving: string, place: Place): number {
  const siblings = children(blocks, place.under).filter((block) => block.id !== moving);
  const index = place.after ? siblings.findIndex((block) => block.id === place.after) : -1;
  const previous = index >= 0 ? siblings[index].position : undefined;
  const next = siblings[index + 1]?.position;
  if (previous !== undefined && next !== undefined) return (previous + next) / 2;
  if (previous !== undefined) return previous + 1;
  if (next !== undefined) return next - 1;
  return 1;
}

export function place(blocks: DailyBlock[], id: string, target: Place): DailyBlock[] {
  const position = slot(blocks, id, target);
  return blocks.map((block) =>
    block.id === id ? { ...block, parent: target.under, position } : block,
  );
}

/** Tab: the block becomes the last child of the sibling before it. */
export function indentPlace(blocks: readonly DailyBlock[], id: string): Place | undefined {
  const block = blocks.find((item) => item.id === id);
  if (!block) return undefined;
  const siblings = children(blocks, block.parent);
  const previous = siblings[siblings.findIndex((item) => item.id === id) - 1];
  if (!previous) return undefined;
  return { under: previous.id, after: children(blocks, previous.id).at(-1)?.id };
}

/** Shift+Tab: the block follows its parent, one level up. */
export function outdentPlace(blocks: readonly DailyBlock[], id: string): Place | undefined {
  const block = blocks.find((item) => item.id === id);
  const parent = block?.parent && blocks.find((item) => item.id === block.parent);
  if (!parent) return undefined;
  return { under: parent.parent, after: parent.id };
}

export type OutlineKey =
  'split' | 'toggle' | 'indent' | 'outdent' | 'remove' | 'previous' | 'next' | 'leave';

/** The outline's shortcut actions, by what each does. */
const OUTLINE_COMMANDS = {
  daily_toggle: 'toggle',
  daily_indent: 'indent',
  daily_outdent: 'outdent',
} as const satisfies Partial<Record<KeyAction, OutlineKey>>;

/** The outline shortcut `event` is, if it is one. */
export function outlineCommand(
  event: KeyboardEvent,
  config: Config,
): keyof typeof OUTLINE_COMMANDS | undefined {
  return (Object.keys(OUTLINE_COMMANDS) as (keyof typeof OUTLINE_COMMANDS)[]).find((action) =>
    pressed(config, action, event),
  );
}

/** What an outline key does, from the caret and the block's state. */
export function outlineKey(
  event: KeyboardEvent,
  state: { start: number; end: number; length: number; nested: boolean },
  config: Config,
): OutlineKey | undefined {
  const mod = event.metaKey || event.ctrlKey;
  const collapsed = state.start === state.end;
  const command = outlineCommand(event, config);
  if (command) return OUTLINE_COMMANDS[command];
  if (event.key === 'Enter' && !mod && !event.shiftKey && !event.altKey) return 'split';
  if (event.key === 'Escape') return 'leave';
  if (event.key === 'Backspace' && collapsed && state.start === 0 && !mod) {
    if (state.length === 0) return 'remove';
    if (state.nested) return 'outdent';
  }
  if (event.key === 'ArrowUp' && collapsed && state.start === 0 && !event.shiftKey)
    return 'previous';
  if (event.key === 'ArrowDown' && collapsed && state.end === state.length && !event.shiftKey)
    return 'next';
  return undefined;
}

/** A day as a Markdown list, for the clipboard. */
export function dayMarkdown(date: string, blocks: readonly DailyBlock[]): string {
  const lines = rows(blocks).map(({ block, depth }) => {
    return `${'  '.repeat(depth)}- [${block.checked ? 'x' : ' '}] ${block.text}`;
  });
  return `# ${date}\n\n${lines.join('\n')}\n`;
}

/** `date` (YYYY-MM-DD) moved by `days`, in local calendar days. */
export function shiftDate(date: string, days: number): string {
  const [year, month, day] = date.split('-').map(Number);
  const moved = new Date(year, month - 1, day + days);
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${moved.getFullYear()}-${pad(moved.getMonth() + 1)}-${pad(moved.getDate())}`;
}

function localDate(date: string): Date {
  const [year, month, day] = date.split('-').map(Number);
  return new Date(year, month - 1, day);
}

/** A heading for a day, in the user's locale: "Thursday, October 16". */
export function dayTitle(date: string, today: string): string {
  const value = localDate(date);
  const sameYear = date.slice(0, 4) === today.slice(0, 4);
  return value.toLocaleDateString(undefined, {
    weekday: 'long',
    month: 'long',
    day: 'numeric',
    ...(sameYear ? {} : { year: 'numeric' }),
  });
}

/** A short day for links: "Oct 16". */
export function shortDay(date: string): string {
  return localDate(date).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

/** A stable hue for a thread, so its marker keeps its color everywhere. */
export function hue(name: string): number {
  let hash = 0;
  for (const char of name) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
  return hash % 360;
}
