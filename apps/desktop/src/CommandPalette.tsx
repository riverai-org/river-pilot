import { useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { createPortal, flushSync } from 'react-dom';
import { requestShareOpen, useActiveShareKey } from './artifactShares';
import { buildCommands, suggestedCommands } from './commands';
import { highlight } from './FilePicker';
import { fileHost } from './hosts';
import { claimEscape, onBackdropClick, SharedClient, ThreadTitles, useEscape } from './hooks';
import { imeKey } from './keys';
import {
  SCOPES,
  buildSections,
  rowScope,
  type Marks,
  type Row,
  type Scope,
  type Section,
} from './paletteSearch';
import { reportUnscoped } from './report';
import type { SettingTarget } from './settingsIndex';
import { ThreadIndicator, threadIndicatorState } from './ThreadIndicator';
import { waitingForLabel } from './ThreadWaits';
import type { Config, Thread } from './types';
import { track } from './usage';
import { useFileMatches } from './useFileMatches';
import {
  OPEN_MACHINE_FILE,
  OPEN_WORKSPACE_DOCUMENT,
  workspacePath,
  type MachineFileRequest,
  type WorkspaceDocumentRequest,
} from './workspace';

const SCOPE_LABELS: Record<Scope, string> = {
  all: 'All',
  commands: 'Commands',
  threads: 'Threads',
  files: 'Files',
  settings: 'Settings',
};

const PLACEHOLDERS: Record<Scope, string> = {
  all: 'Search or run a command',
  commands: 'Search commands',
  threads: 'Search threads by title',
  files: 'Search files by name or path',
  settings: 'Search settings',
};

const PLACEMENTS = { backlog: 'Backlog', retired: 'Retired' };

const GLYPHS = {
  command: 'M4 4l4 4-4 4M9 12h4',
  file: 'M4 2h5l3 3v9H4zM9 2v3h3',
  setting: 'M2 5h7M12 5h2M2 11h2M7 11h7M10.5 3.5v3M5.5 9.5v3',
};

function Glyph({ path }: { path: string }) {
  return (
    <svg
      viewBox="0 0 16 16"
      width="14"
      height="14"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.3"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={path} />
    </svg>
  );
}

/** `text` with its matched ranges marked; overlapping ranges mark once. */
function marked(text: string, marks: Marks): ReactNode {
  const parts: ReactNode[] = [];
  let at = 0;
  for (const [start, end] of [...marks].sort((a, b) => a[0] - b[0])) {
    if (start < at) continue;
    parts.push(text.slice(at, start), <mark key={start}>{text.slice(start, end)}</mark>);
    at = end;
  }
  return [...parts, text.slice(at)];
}

function runnable(row: Row) {
  return row.kind !== 'command' || row.command.enabled;
}

/**
 * ⌘K: one box over commands, threads, the open thread's files and settings.
 * Everything but files filters as the key lands; files answer from the
 * quick-open worker when it has them.
 */
export function CommandPalette({
  config,
  threads,
  thread,
  fileThread,
  split,
  needs,
  select,
  openSettings,
  refreshThread,
  refreshAll,
  devDebug = false,
  openNextMessageDebug,
  toggleInlineTabStatus,
  initialQuery = '',
  initialScope = 'all',
  close,
}: {
  config: Config;
  threads: Thread[];
  /** The open thread. */
  thread: Thread | undefined;
  /** Explicit thread whose workspace Files scope searches (e.g. from a peer message's missing-file popover). */
  fileThread?: Thread;
  /** Two threads are side by side. */
  split: boolean;
  /** How many things wait on the user. */
  needs: number;
  select(threadId: string): void;
  /** Opens Settings, on `target` when there is one. */
  openSettings(target?: SettingTarget): void;
  refreshThread(): void;
  refreshAll(): void;
  devDebug?: boolean;
  openNextMessageDebug?(): void;
  toggleInlineTabStatus?(): void;
  initialQuery?: string;
  initialScope?: Scope;
  close(): void;
}) {
  const [query, setQuery] = useState(initialQuery);
  const [scope, setScope] = useState<Scope>(initialScope);
  const [chosen, setChosen] = useState<string>();
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  useEscape(true, close);
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    input.current?.focus();
    return () => previous?.focus({ preventScroll: true });
  }, []);

  const sharedClient = useContext(SharedClient);
  const activeShareKey = useActiveShareKey();
  const commands = useMemo(
    () =>
      buildCommands({
        config,
        thread,
        split,
        refreshThread,
        refreshAll,
        shareArtifact:
          !sharedClient && activeShareKey ? () => requestShareOpen(activeShareKey) : undefined,
        devDebug,
        openNextMessageDebug,
        toggleInlineTabStatus,
      }),
    [
      config,
      thread,
      split,
      refreshThread,
      refreshAll,
      sharedClient,
      activeShareKey,
      devDebug,
      openNextMessageDebug,
      toggleInlineTabStatus,
    ],
  );
  const suggested = useMemo(
    () => suggestedCommands(commands, { thread, needs }),
    [commands, thread, needs],
  );
  const searchThread = fileThread ?? thread;
  const listed = useFileMatches(
    searchThread && workspacePath(searchThread),
    searchThread ? (fileHost(searchThread) ?? null) : null,
    query,
  );
  const files = useMemo(
    () =>
      searchThread && {
        results: listed.matches?.results ?? [],
        status: listed.error
          ? `Files could not be listed: ${listed.error}`
          : !listed.paths
            ? 'Listing files…'
            : listed.matches?.query === query
              ? 'No file matches.'
              : 'Searching…',
      },
    [searchThread, listed.matches, listed.paths, listed.error, query],
  );
  const sections = useMemo(
    () => buildSections({ query, scope, commands, suggested, threads, current: thread?.id, files }),
    [query, scope, commands, suggested, threads, thread?.id, files],
  );
  const rows = sections.flatMap((section) => section.rows);
  const active = rows.find((row) => row.key === chosen && runnable(row)) ?? rows.find(runnable);
  const activeIndex = active ? rows.indexOf(active) : -1;
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [active?.key]);

  const scopes = SCOPES.filter((each) => each !== 'files' || searchThread);
  const narrower = (from: Scope, step: 1 | -1): Scope =>
    from === 'all' && step === 1 && active
      ? rowScope(active)
      : scopes[(scopes.indexOf(from) + step + scopes.length) % scopes.length];
  const narrow = (step: 1 | -1) => {
    setScope(narrower(scope, step));
    setChosen(undefined);
  };
  const move = (step: 1 | -1) => {
    const order = rows.filter(runnable);
    if (!order.length) return;
    const at = active ? order.indexOf(active) : -1;
    setChosen(order[(at + step + order.length) % order.length].key);
  };
  const run = (row: Row) => {
    if (!runnable(row)) return;
    // The palette closes, and gives the focus back, before the command moves it.
    flushSync(close);
    try {
      // What kind of row, never which.
      track({ event: 'palette_picked', kind: row.kind });
      // A command reports itself where it runs.
      if (row.kind === 'command') row.command.run();
      else if (row.kind === 'thread') select(row.thread.id);
      else if (row.kind === 'setting') openSettings(row.target);
      else if (searchThread) {
        if (searchThread.id !== thread?.id) {
          const base = workspacePath(searchThread).replace(/\/+$/, '');
          const matched = row.match.path;
          const resolved =
            matched.startsWith('/') || matched === '~' || matched.startsWith('~/')
              ? matched
              : `${base}/${matched.replace(/^\.\//, '')}`;
          window.dispatchEvent(
            new CustomEvent(OPEN_MACHINE_FILE, {
              detail: {
                path: resolved,
                host: fileHost(searchThread) ?? null,
                threadId: searchThread.id,
              } satisfies MachineFileRequest,
            }),
          );
        } else {
          window.dispatchEvent(
            new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
              detail: {
                document: row.match.path,
                threadId: searchThread.id,
              } satisfies WorkspaceDocumentRequest,
            }),
          );
        }
      }
    } catch (error) {
      reportUnscoped(error);
    }
  };

  return createPortal(
    <div className="commands-overlay" onClick={onBackdropClick(close)}>
      <section
        className="commands"
        role="dialog"
        aria-modal="true"
        aria-label="Command palette"
        onKeyDown={(event) => {
          if (imeKey(event.nativeEvent)) return;
          if (event.key === 'Escape') {
            // Before anything open beneath takes the press.
            if (claimEscape(event.nativeEvent)) close();
          } else if (event.key === 'Tab') {
            event.preventDefault();
            input.current?.focus();
            narrow(event.shiftKey ? -1 : 1);
          } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            move(event.key === 'ArrowDown' ? 1 : -1);
          } else if (event.key === 'Enter') {
            event.preventDefault();
            if (active) run(active);
          } else if (event.key === 'Backspace' && !query && scope !== 'all') {
            event.preventDefault();
            setScope('all');
            setChosen(undefined);
          }
        }}
      >
        <div className="commands-input">
          <Glyph path="M7 2.5a4.5 4.5 0 1 0 0 9a4.5 4.5 0 0 0 0-9zM10.3 10.3L14 14" />
          <input
            ref={input}
            role="combobox"
            aria-label={PLACEHOLDERS[scope]}
            aria-expanded="true"
            aria-controls="commands-list"
            aria-activedescendant={active ? `commands-row-${activeIndex}` : undefined}
            autoComplete="off"
            spellCheck={false}
            placeholder={PLACEHOLDERS[scope]}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setChosen(undefined);
            }}
          />
          <button
            type="button"
            className="commands-scope"
            aria-label={`Showing ${SCOPE_LABELS[scope].toLowerCase()}. Show ${SCOPE_LABELS[narrower(scope, 1)].toLowerCase()}`}
            onClick={() => {
              narrow(1);
              input.current?.focus();
            }}
          >
            {SCOPE_LABELS[scope]}
          </button>
          <kbd>Esc</kbd>
        </div>
        <div
          ref={list}
          className="commands-list"
          id="commands-list"
          role="listbox"
          aria-label="Results"
        >
          {sections.map((section) => (
            <Group
              key={section.id}
              section={section}
              offset={rows.indexOf(section.rows[0])}
              active={active}
              choose={setChosen}
              run={run}
            />
          ))}
          {sections.length === 0 && <p className="commands-status">Nothing matches.</p>}
        </div>
        <footer>
          <span>
            <kbd>↑</kbd>
            <kbd>↓</kbd>move
          </span>
          <span>
            <kbd>↵</kbd>run
          </span>
          <span>
            <kbd>Tab</kbd>
            {`show ${SCOPE_LABELS[narrower(scope, 1)].toLowerCase()}`}
          </span>
          <span className="commands-count">{commands.length} commands</span>
        </footer>
      </section>
    </div>,
    document.body,
  );
}

function Group({
  section,
  offset,
  active,
  choose,
  run,
}: {
  section: Section;
  /** The index of its first row in the whole list. */
  offset: number;
  active: Row | undefined;
  choose(key: string): void;
  run(row: Row): void;
}) {
  const heading = `commands-group-${section.id}`;
  return (
    <div role="group" aria-labelledby={heading}>
      <div className="commands-heading" id={heading}>
        {section.title}
        {section.total > section.rows.length && (
          <small>
            {section.rows.length} of {section.total}
          </small>
        )}
      </div>
      {section.rows.map((row, index) => (
        <div
          key={row.key}
          role="option"
          id={`commands-row-${offset + index}`}
          aria-selected={row === active}
          aria-disabled={!runnable(row)}
          onMouseMove={() => {
            if (runnable(row) && row !== active) choose(row.key);
          }}
          onClick={() => run(row)}
        >
          <RowBody row={row} />
        </div>
      ))}
      {section.rows.length === 0 && section.status && (
        <p className="commands-status" role="status">
          {section.status}
        </p>
      )}
    </div>
  );
}

function RowBody({ row }: { row: Row }) {
  const titles = useContext(ThreadTitles);
  switch (row.kind) {
    case 'command':
      return (
        <>
          <Glyph path={GLYPHS.command} />
          <span className="commands-title">{marked(row.command.title, row.marks)}</span>
          <span className="commands-detail">{row.command.group}</span>
          {row.command.shortcut && <kbd>{row.command.shortcut}</kbd>}
        </>
      );
    case 'thread': {
      const { thread } = row;
      const { placement, title } = thread;
      const indicator = {
        status: thread.status,
        unread: thread.unread,
        sleep: thread.sleep,
        persistent: thread.persistent,
        queuePaused: thread.queuePaused,
        nudge: thread.nudge,
        waitingOn: waitingForLabel(thread, titles),
      };
      const state = threadIndicatorState(indicator).label;
      return (
        <>
          <ThreadIndicator {...indicator} nativeTooltip={false} />
          <span className="commands-title">{marked(title, row.marks)}</span>
          <span className="commands-detail">
            {placement === 'active' ? state : `${state} · ${PLACEMENTS[placement]}`}
          </span>
        </>
      );
    }
    case 'file':
      return (
        <>
          <Glyph path={GLYPHS.file} />
          <span className="commands-title commands-path">{highlight(row.match)}</span>
        </>
      );
    case 'setting':
      return (
        <>
          <Glyph path={GLYPHS.setting} />
          <span className="commands-title">{marked(row.title, row.marks)}</span>
          <span className="commands-detail">{row.page}</span>
        </>
      );
  }
}
