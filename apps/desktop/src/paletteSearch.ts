import type { Command } from './commands';
import type { FileMatch } from './fileSearch';
import { SETTINGS_INDEX, type SettingTarget } from './settingsIndex';
import { fold, searchTerms } from './settingsSearch';
import type { Thread } from './types';

/** What the palette lists: everything, or one kind of thing. */
export type Scope = 'all' | 'commands' | 'threads' | 'files' | 'settings';
export const SCOPES: Scope[] = ['all', 'commands', 'threads', 'files', 'settings'];

/** Where a title matched, as `[start, end)` offsets into it. */
export type Marks = readonly (readonly [number, number])[];

export type Row =
  | { key: string; kind: 'command'; command: Command; marks: Marks }
  | { key: string; kind: 'thread'; thread: Thread; marks: Marks }
  | { key: string; kind: 'file'; match: FileMatch }
  | {
      key: string;
      kind: 'setting';
      target: SettingTarget;
      title: string;
      page: string;
      marks: Marks;
    };

export interface Section {
  id: 'suggested' | Exclude<Scope, 'all'>;
  title: string;
  rows: Row[];
  /** How many match, of which `rows` shows the first. */
  total: number;
  /** What to say in place of rows: files still being listed, or why they are not. */
  status?: string;
}

/** Rows per group while every group shows. */
const SHARED_LIMIT = { commands: 6, threads: 5, files: 5, settings: 5 };
/** Rows when one group has the list: enough to scroll, few enough to draw in a frame. */
const SCOPED_LIMIT = 50;

const words = (text: string) => fold(text).split(/[^\p{L}\p{N}]+/u);

/**
 * Where every term sits in `title`, or `null` when one is neither in `title`
 * nor the start of a word of `context`, the name of what the title is under.
 * Settings search matches the same way: every word, in any order, without
 * case or accents.
 */
function matchTerms(title: string, context: string, terms: string[]): Marks | null {
  const folded = fold(title);
  const around = words(context);
  const marks: [number, number][] = [];
  for (const term of terms) {
    const at = folded.indexOf(term);
    if (at >= 0) marks.push([at, at + term.length]);
    else if (!around.some((word) => word.startsWith(term))) return null;
  }
  // Folding can drop characters; offsets then point at the wrong ones.
  return folded.length === title.length ? marks : [];
}

/** Lower is better: the title starts with the text, a word in it does, or neither. */
function rank(title: string, term: string | undefined): number {
  if (!term) return 0;
  const folded = fold(title);
  if (folded.startsWith(term)) return 0;
  return words(title).some((word) => word.startsWith(term)) ? 1 : 2;
}

function byRank<T>(items: T[], score: (item: T) => number): T[] {
  return items
    .map((item, index) => ({ item, index, score: score(item) }))
    .sort((a, b) => a.score - b.score || a.index - b.index)
    .map(({ item }) => item);
}

function commandRows(commands: Command[], terms: string[]): Row[] {
  const rows = commands.flatMap((command): Row[] => {
    const marks = matchTerms(command.title, command.group, terms);
    return marks ? [{ key: `command:${command.id}`, kind: 'command', command, marks }] : [];
  });
  return byRank(rows, (row) =>
    row.kind === 'command' ? rank(row.command.title, terms[0]) + (row.command.enabled ? 0 : 3) : 0,
  );
}

/**
 * Threads whose title contains the text, as the sidebar's search matches
 * titles, most recently used first; with no text, the most recent ones other
 * than the open thread.
 */
function threadRows(threads: Thread[], query: string, current: string | undefined): Row[] {
  const needle = query.trim().toLocaleLowerCase();
  const recent = (a: Thread, b: Thread) => (b.lastUsedAt ?? '').localeCompare(a.lastUsedAt ?? '');
  const rows = threads
    .filter((thread) => !thread.deleted && (needle || thread.id !== current))
    .flatMap((thread): { thread: Thread; at: number }[] => {
      const lower = thread.title.toLocaleLowerCase();
      const at = needle ? lower.indexOf(needle) : 0;
      return at < 0 ? [] : [{ thread, at: lower.length === thread.title.length ? at : -1 }];
    })
    .sort((a, b) => Number(a.at !== 0) - Number(b.at !== 0) || recent(a.thread, b.thread));
  return rows.map(({ thread, at }) => ({
    key: `thread:${thread.id}`,
    kind: 'thread',
    thread,
    marks: needle && at >= 0 ? [[at, at + needle.length]] : [],
  }));
}

function settingRows(terms: string[]): Row[] {
  const rows = SETTINGS_INDEX.flatMap((entry): Row[] => {
    const { page, label, groups } = entry;
    const also = 'also' in entry ? entry.also : '';
    return [
      ...row({ page }, label, 'Settings', terms, also),
      ...groups.flatMap((group) => row({ page, group }, group, label, terms)),
    ];
  });
  return byRank(rows, (row) => (row.kind === 'setting' ? rank(row.title, terms[0]) : 0));
}

function row(
  target: SettingTarget,
  title: string,
  page: string,
  terms: string[],
  also = '',
): Row[] {
  const marks = matchTerms(title, also ? `${page} ${also}` : page, terms);
  return marks
    ? [
        {
          key: `setting:${target.page}/${target.group ?? ''}`,
          kind: 'setting',
          target,
          title,
          page,
          marks,
        },
      ]
    : [];
}

export interface PaletteInput {
  query: string;
  scope: Scope;
  commands: Command[];
  /** The commands that fit the window's state; see `suggestedCommands`. */
  suggested: Command[];
  threads: Thread[];
  /** The open thread's id. */
  current: string | undefined;
  /** The open thread's files that match, or nothing when no thread is open. */
  files: { results: FileMatch[]; status: string } | undefined;
}

/**
 * The palette's list. With every group showing, each gets a few rows and a
 * suggested command is not listed twice; one group alone shows all it has,
 * up to a limit.
 */
export function buildSections(input: PaletteInput): Section[] {
  const { query, scope, files } = input;
  const terms = searchTerms(query);
  const all = scope === 'all';
  const sections: Section[] = [];
  const add = (id: Section['id'], title: string, rows: Row[], limit: number, status?: string) => {
    if (rows.length || status)
      sections.push({ id, title, rows: rows.slice(0, limit), total: rows.length, status });
  };
  const limit = (group: keyof typeof SHARED_LIMIT) => (all ? SHARED_LIMIT[group] : SCOPED_LIMIT);

  const suggested = all ? commandRows(input.suggested, terms) : [];
  add('suggested', 'Suggested', suggested, suggested.length);
  if (all || scope === 'commands') {
    const taken = new Set(suggested.map((row) => row.key));
    const rows = commandRows(input.commands, terms).filter((row) => !taken.has(row.key));
    add('commands', 'Commands', rows, limit('commands'));
  }
  if (all || scope === 'threads')
    add('threads', 'Threads', threadRows(input.threads, query, input.current), limit('threads'));
  // Every file matches no text, so the shared list waits for some.
  if (files && (scope === 'files' || (all && terms.length > 0))) {
    const rows = files.results.map((match): Row => ({
      key: `file:${match.path}`,
      kind: 'file',
      match,
    }));
    add('files', 'Files', rows, limit('files'), all ? undefined : files.status);
  }
  // With no text the shared list leaves settings to their own group.
  if (scope === 'settings' || (all && terms.length > 0))
    add('settings', 'Settings', settingRows(terms), limit('settings'));
  return sections;
}

/** The group a row narrows to. */
export function rowScope(row: Row): Exclude<Scope, 'all'> {
  return row.kind === 'command'
    ? 'commands'
    : row.kind === 'thread'
      ? 'threads'
      : row.kind === 'file'
        ? 'files'
        : 'settings';
}
