import {
  Fragment,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type Ref,
  type RefObject,
} from 'react';
import { backend } from './api';
import { hostLabel } from './hosts';
import { imeKey } from './keys';
import { threadSegments, threadTree, type ThreadBranch } from './threadTree';
import type { Thread, Warp } from './types';

export interface SearchHit {
  itemId: string;
  seq: number;
  kind: 'user' | 'agent' | 'peer' | 'tool';
  tool?: string | null;
  snippet: string;
}

export interface SearchGroup {
  threadId: string;
  count: number;
  hits: SearchHit[];
  /** The bm25 of the group's best hit, lower is better; null without a word query. */
  rank?: number | null;
}

export interface SearchResult {
  explain: string;
  error?: string;
  groups: SearchGroup[];
  indexing: number | null;
  totalThreads?: number;
  totalHits?: number;
  partial?: { scanned: number } | null;
  /** Hosts whose threads this daemon holds replicas of; absent from an older daemon. */
  hosts?: { host: string; askable: boolean }[];
  /** Whether tool output was searched; absent from an older daemon. */
  toolOutput?: boolean;
}

/**
 * One owner's part in a search: asked and not yet answered, answered, or
 * searched only through the copies held here.
 */
export type PeerAnswer =
  { state: 'asking'; request: number; last?: Answered } | Answered | { state: 'unreached' };

interface Answered {
  state: 'answered';
  groups: SearchGroup[];
  complete: boolean;
  indexing: boolean;
}

/** The answer an owner's part shows: its latest, kept while it is asked again. */
function shownAnswer(answer: PeerAnswer): Answered | undefined {
  if (answer.state === 'answered') return answer;
  return answer.state === 'asking' ? answer.last : undefined;
}

interface PeerResults {
  key: string;
  hosts: Record<string, PeerAnswer>;
}

/**
 * `local` with each answering owner's groups in place of the held copies'.
 * A complete answer replaces every held group of the owner's threads. A
 * partial one adds its hits to the held ones of the same thread. A group
 * for a thread another host owns here is ignored.
 */
export function mergePeers(
  local: SearchGroup[],
  peers: Record<string, PeerAnswer>,
  threads: Map<string, Thread>,
  sort: 'relevance' | 'recent',
): SearchGroup[] {
  const answers = Object.entries(peers).flatMap(([host, answer]) => {
    const shown = shownAnswer(answer);
    return shown ? [{ host, ...shown }] : [];
  });
  if (!answers.length) return local;
  const complete = new Set(
    answers.filter((answer) => answer.complete).map((answer) => answer.host),
  );
  const byThread = new Map(
    local
      .filter((group) => !complete.has(threads.get(group.threadId)?.host ?? ''))
      .map((group) => [group.threadId, group]),
  );
  const owned = answers.flatMap((answer) =>
    answer.groups.filter((group) => threads.get(group.threadId)?.host === answer.host),
  );
  for (const theirs of owned) {
    const held = byThread.get(theirs.threadId);
    const extra = held?.hits.filter((hit) => !theirs.hits.some((own) => own.itemId === hit.itemId));
    byThread.set(
      theirs.threadId,
      held && extra
        ? {
            ...theirs,
            count: Math.max(theirs.count, held.count, theirs.hits.length + extra.length),
            hits: [...theirs.hits, ...extra].sort((a, b) => a.seq - b.seq),
            rank:
              typeof held.rank === 'number'
                ? Math.min(held.rank, theirs.rank ?? held.rank)
                : theirs.rank,
          }
        : theirs,
    );
  }
  const merged = [...byThread.values()];
  if (sort === 'relevance' && merged.every((group) => typeof group.rank === 'number')) {
    return merged.sort((a, b) => (a.rank as number) - (b.rank as number));
  }
  const used = (group: SearchGroup) => threads.get(group.threadId)?.lastUsedAt ?? '';
  return merged.sort((a, b) => used(b).localeCompare(used(a)));
}

const DEBOUNCE_MS = 120;
/** Title matches shown before a "more" row, so message results stay in view. */
const TITLE_LIMIT = 8;
/** How often a search reruns while history is still being indexed. */
export const INDEXING_REFRESH_MS = 1000;

/** `snippet` with the backend's \u0001…\u0002 match markers as <mark>. */
function Snippet({ text }: { text: string }) {
  return (
    <>
      {text.split('\u0001').map((part, index) => {
        if (index === 0) return <Fragment key={index}>{part}</Fragment>;
        const [match, rest = ''] = part.split('\u0002');
        return (
          <Fragment key={index}>
            <mark>{match}</mark>
            {rest}
          </Fragment>
        );
      })}
    </>
  );
}

function source(hit: SearchHit) {
  if (hit.kind === 'tool') return hit.tool ?? 'tool';
  return { user: 'You', agent: 'Agent', peer: 'Peer' }[hit.kind];
}

/** `title` with the first case-insensitive occurrence of `needle` marked. */
function TitleMatch({ title, needle }: { title: string; needle: string }) {
  const lower = title.toLocaleLowerCase();
  const at = lower.indexOf(needle);
  if (at < 0 || lower.length !== title.length) return <>{title}</>;
  return (
    <>
      {title.slice(0, at)}
      <mark>{title.slice(at, at + needle.length)}</mark>
      {title.slice(at + needle.length)}
    </>
  );
}

function flatten(branch: ThreadBranch): Thread[] {
  return [branch.thread, ...branch.children.flatMap(flatten)];
}

/**
 * What a thread's sidebar row offers, offered on its rows here too, so a
 * thread found by search can be retired, restored, renamed, and so on.
 */
export interface ThreadRowControls {
  /** Opens the thread's context menu at a point on `row`. */
  menu(threadId: string, x: number, y: number, row?: Element): void;
  /** The thread whose move waits on a confirmation pointing at its row. */
  confirming?: string;
  /** The row's hover actions. */
  actions(thread: Thread): ReactNode;
  /** The name field while the thread is being renamed, else nothing. */
  rename(thread: Thread): ReactNode;
}

/**
 * A result row that stands for a thread, `children` being the row itself:
 * the thread's context menu opens on it and its hover actions show beside it.
 */
function ThreadRow({
  thread,
  controls,
  onMenu,
  children,
}: {
  thread: Thread;
  controls: ThreadRowControls;
  onMenu(): void;
  children: ReactNode;
}) {
  return (
    <div
      className="search-thread-row"
      data-confirming={controls.confirming === thread.id || undefined}
      onContextMenu={(event) => {
        event.preventDefault();
        onMenu();
        controls.menu(thread.id, event.clientX, event.clientY, event.currentTarget);
      }}
    >
      {children}
      {controls.actions(thread)}
    </div>
  );
}

export interface SearchPaneHandle {
  /** Arrow keys, Enter, and Escape typed in the sidebar's search box. */
  key(event: React.KeyboardEvent): void;
}

const PLACEMENTS: Thread['placement'][] = ['active', 'backlog', 'retired'];

/** One openable row: a title match, or a thread's or a hit's row under Messages. */
interface Row {
  threadId: string;
  itemId?: string;
  title?: boolean;
}

/** A row's identity, which keeps the keyboard selection on it as rows move. */
function rowKey(row: Row) {
  return `${row.title ? 'title' : 'match'}/${row.threadId}/${row.itemId ?? ''}`;
}

/**
 * The sidebar's one search box. Text in it replaces the thread list with
 * {@link SearchPane}; Esc clears it, or leaves it when already empty.
 */
export function SearchBox({
  ref,
  pane,
  query,
  setQuery,
  shortcut,
}: {
  ref: Ref<HTMLInputElement>;
  pane: RefObject<SearchPaneHandle | null>;
  query: string;
  setQuery(query: string): void;
  shortcut: string;
}) {
  return (
    <input
      ref={ref}
      className="thread-search"
      aria-label="Search threads"
      placeholder="Search threads…"
      title={`Search thread titles and messages (${shortcut})`}
      spellCheck={false}
      value={query}
      onChange={(event) => setQuery(event.target.value)}
      onKeyDown={(event) => {
        if (imeKey(event.nativeEvent)) return;
        if (event.key === 'Escape') {
          event.preventDefault();
          if (query) setQuery('');
          else event.currentTarget.blur();
        } else pane.current?.key(event);
      }}
    />
  );
}

/**
 * Results for the sidebar's search box: threads whose title contains the
 * text, then matching messages across every thread, grouped by thread.
 * Opening a result leaves the query and results in place so the next one is
 * a click away.
 */
export function SearchPane({
  ref,
  query,
  setQuery,
  threads,
  warps,
  toolOutput,
  controls,
  openMatch,
  clear,
}: {
  ref?: Ref<SearchPaneHandle>;
  query: string;
  setQuery(query: string): void;
  threads: Thread[];
  warps: Warp[];
  toolOutput: boolean;
  controls: ThreadRowControls;
  openMatch(threadId: string, itemId?: string): void;
  clear(): void;
}) {
  const [wide, setWide] = useState(false);
  const [sort, setSort] = useState<'relevance' | 'recent'>('relevance');
  const [help, setHelp] = useState(false);
  const [result, setResult] = useState<SearchResult>();
  const [resultKey, setResultKey] = useState('');
  const [peers, setPeersState] = useState<PeerResults>({ key: '', hosts: {} });
  const peersNow = useRef(peers);
  const [loading, setLoading] = useState(false);
  const [failure, setFailure] = useState('');
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  const [active, setActive] = useState(0);
  const [selected, setSelected] = useState<string>();
  const [opened, setOpened] = useState<string>();
  const [allTitles, setAllTitles] = useState(false);
  /** The thread row whose context menu opened last, where a rename from it shows. */
  const [menuRow, setMenuRow] = useState<string>();
  const [refresh, setRefresh] = useState(0);
  const latest = useRef(0);
  const list = useRef<HTMLDivElement>(null);

  const params = useMemo(() => ({ query, context: wide ? 32 : 12, sort }), [query, wide, sort]);
  // A new search starts at its first row and with its title list folded.
  const [asked, setAsked] = useState(params);
  if (asked.query !== query || asked.context !== params.context || asked.sort !== sort) {
    setAsked(params);
    setActive(0);
    setSelected(undefined);
    if (asked.query !== query) setAllTitles(false);
  }
  // `refresh` reruns the same search as indexing fills in history; a change
  // of tool output reindexes, so it reruns the search too.
  useEffect(() => {
    const request = ++latest.current;
    if (!params.query.trim()) return;
    const key = JSON.stringify({ ...params, toolOutput });
    const setPeers = (
      change: (hosts: Record<string, PeerAnswer>) => Record<string, PeerAnswer>,
    ) => {
      if (peersNow.current.key !== key) return;
      peersNow.current = { key, hosts: change(peersNow.current.hosts) };
      setPeersState(peersNow.current);
    };
    const ask = (host: string) => {
      setPeers((hosts) => ({
        ...hosts,
        [host]: { state: 'asking', request, last: hosts[host] && shownAnswer(hosts[host]) },
      }));
      const settle = (answer: PeerAnswer) =>
        setPeers((hosts) => {
          const current = hosts[host];
          if (current?.state !== 'asking' || current.request !== request) return hosts;
          return { ...hosts, [host]: answer };
        });
      backend<SearchResult>('search_threads', { ...params, host, toolOutput }).then(
        (answer) =>
          settle(
            answer.error || answer.toolOutput === undefined
              ? { state: 'unreached' }
              : {
                  state: 'answered',
                  groups: answer.groups,
                  indexing: answer.indexing != null,
                  complete:
                    answer.indexing == null &&
                    !answer.partial &&
                    answer.toolOutput === toolOutput &&
                    (answer.totalThreads ?? 0) <= answer.groups.length,
                },
          ),
        () => settle({ state: 'unreached' }),
      );
    };
    const timer = window.setTimeout(() => {
      setLoading(true);
      backend<SearchResult>('search_threads', params).then(
        (next) => {
          if (request !== latest.current) return;
          setResult(next);
          setResultKey(key);
          setFailure('');
          setLoading(false);
          if (peersNow.current.key !== key) peersNow.current = { key, hosts: {} };
          for (const { host, askable } of next.hosts ?? []) {
            const current = peersNow.current.hosts[host];
            if (!askable) setPeers((hosts) => ({ ...hosts, [host]: { state: 'unreached' } }));
            else if (current?.state === 'unreached') continue;
            else if (current?.state === 'answered' && !current.indexing) continue;
            else if (current?.state !== 'asking') ask(host);
          }
          setPeersState(peersNow.current);
        },
        (error) => {
          if (request !== latest.current) return;
          setFailure(String(error));
          setLoading(false);
        },
      );
    }, DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [params, toolOutput, refresh]);
  const answered = useMemo(
    (): Record<string, PeerAnswer> => (peers.key === resultKey ? peers.hosts : {}),
    [peers, resultKey],
  );
  const indexing =
    !!query.trim() &&
    (result?.indexing != null ||
      Object.values(answered).some((answer) => shownAnswer(answer)?.indexing));
  useEffect(() => {
    if (!indexing) return;
    const timer = window.setTimeout(() => setRefresh((count) => count + 1), INDEXING_REFRESH_MS);
    return () => window.clearTimeout(timer);
  }, [indexing, result]);

  /** The threads the sidebar shows; a deleted one stays in `threads` only as an empty row. */
  const shownThreads = useMemo(() => threads.filter((thread) => !thread.deleted), [threads]);
  const titles = useMemo(
    () => new Map(shownThreads.map((thread) => [thread.id, thread])),
    [shownThreads],
  );
  const colors = useMemo(() => new Map(warps.map((warp) => [warp.id, warp.color])), [warps]);
  /** Every thread in sidebar order: active, backlog, then retired. */
  const ordered = useMemo(() => {
    const roots = threadTree(shownThreads);
    return PLACEMENTS.flatMap((placement) =>
      threadSegments(roots, warps, placement).flatMap((segment) =>
        segment.branches.flatMap(flatten),
      ),
    );
  }, [shownThreads, warps]);
  const needle = query.trim().toLocaleLowerCase();
  const titleMatches = useMemo(
    () =>
      needle ? ordered.filter((thread) => thread.title.toLocaleLowerCase().includes(needle)) : [],
    [ordered, needle],
  );
  const shownTitles = allTitles ? titleMatches : titleMatches.slice(0, TITLE_LIMIT);
  const shown = query.trim() ? result : undefined;
  // A thread closed or deleted after the search ran takes its matches with it,
  // and gets them back if the close is refused.
  const groups = useMemo(
    () =>
      mergePeers(shown?.groups ?? [], answered, titles, sort).flatMap((group) => {
        const thread = titles.get(group.threadId);
        return thread ? [{ ...group, thread }] : [];
      }),
    [shown, answered, titles, sort],
  );
  const partly = shown
    ? Object.entries(answered).flatMap(([host, answer]) =>
        answer.state === 'unreached' || shownAnswer(answer)?.complete === false ? [host] : [],
      )
    : [];
  const asking = Object.values(answered).some((answer) => answer.state === 'asking');
  /** Every openable row, in display order, for arrow-key navigation. */
  const rows = useMemo(
    () => [
      ...shownTitles.map((thread): Row => ({ threadId: thread.id, title: true })),
      ...groups.flatMap((group): Row[] => {
        if (!group.hits.length) return [{ threadId: group.threadId }];
        if (collapsed.has(group.threadId)) return [];
        return group.hits.map((hit) => ({ threadId: group.threadId, itemId: hit.itemId }));
      }),
    ],
    [shownTitles, groups, collapsed],
  );
  const kept = selected === undefined ? -1 : rows.findIndex((row) => rowKey(row) === selected);
  const current = kept >= 0 ? kept : Math.min(active, rows.length - 1);

  function select(index: number) {
    setActive(index);
    setSelected(rows[index] && rowKey(rows[index]));
  }

  function open(index: number) {
    const { threadId, itemId } = rows[index];
    select(index);
    setOpened(`${threadId}/${itemId ?? ''}`);
    openMatch(threadId, itemId);
  }

  function key(event: React.KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      clear();
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const next = Math.max(
        0,
        Math.min(rows.length - 1, current + (event.key === 'ArrowDown' ? 1 : -1)),
      );
      select(next);
      list.current?.querySelector(`[data-row="${next}"]`)?.scrollIntoView({ block: 'nearest' });
    } else if (event.key === 'Enter' && rows[current]) {
      event.preventDefault();
      open(current);
    }
  }
  useImperativeHandle(ref, () => ({ key }));

  const warpStyle = (thread: Thread | undefined) => {
    const warp = thread?.warp ? colors.get(thread.warp) : undefined;
    return warp == null ? undefined : ({ '--warp': `var(--warp-${warp})` } as CSSProperties);
  };
  /** The thread's rename field, when it is renamed from the menu of the row at `where`. */
  const renameField = (where: string, thread: Thread) =>
    menuRow === where ? controls.rename(thread) : undefined;
  const output = /(^|\s)in:output(\s|$)/i.test(query);
  let row = 0;
  return (
    <section
      className="search-pane"
      aria-label="Search results"
      onKeyDown={(event) => {
        // A thread's hover actions take their own keys.
        if (!(event.target as Element).closest('.thread-actions')) key(event);
      }}
    >
      <div className="search-pane-top">
        {shown?.explain && (
          <p className="search-explain" aria-label="How the search was read">
            {shown.explain}
          </p>
        )}
        <div className="search-controls">
          <select
            aria-label="Sort results"
            value={sort}
            onChange={(event) => setSort(event.target.value as 'relevance' | 'recent')}
          >
            <option value="relevance">Best match</option>
            <option value="recent">Recent threads</option>
          </select>
          <button
            aria-pressed={wide}
            className="search-chip"
            onClick={() => {
              setWide(!wide);
            }}
          >
            More context
          </button>
          {toolOutput && (
            <button
              aria-pressed={output}
              className="search-chip"
              onClick={() => {
                setQuery(
                  output
                    ? query.replace(/(^|\s)in:output(?=\s|$)/i, '').trim()
                    : `${query.trim()} in:output`.trim(),
                );
              }}
            >
              Tool output
            </button>
          )}
          <button
            aria-pressed={help}
            aria-label="Search syntax"
            title="Search syntax"
            className="search-chip search-help-toggle"
            onClick={() => {
              setHelp(!help);
            }}
          >
            ?
          </button>
        </div>
      </div>
      <div className="search-results" ref={list} aria-busy={loading}>
        {help && (
          <div className="search-help muted">
            <p>Titles containing the text, then messages matching it.</p>
            <ul>
              <li>
                <code>"exact phrase"</code>, <code>-exclude</code>, <code>a OR b</code>
              </li>
              <li>
                <code>title:</code> <code>from:user</code> <code>from:agent</code>{' '}
                <code>tool:bash</code> <code>warp:</code>
              </li>
              <li>
                <code>in:retired</code> <code>in:all</code> <code>/regex/</code>{' '}
                <code>match-case:</code>
              </li>
            </ul>
          </div>
        )}
        {shownTitles.length > 0 && (
          <section aria-label="Threads">
            <h3 className="search-section">Threads</h3>
            {shownTitles.map((thread) => {
              const index = row++;
              const where = `title/${thread.id}`;
              const field = renameField(where, thread);
              const Control = field ? 'div' : 'button';
              return (
                <ThreadRow
                  key={thread.id}
                  thread={thread}
                  controls={controls}
                  onMenu={() => setMenuRow(where)}
                >
                  <Control
                    data-row={index}
                    data-match-thread={thread.id}
                    className="search-thread-only search-title"
                    aria-current={opened === `${thread.id}/` || undefined}
                    data-active={index === current || undefined}
                    style={warpStyle(thread)}
                    onClick={field ? undefined : () => open(index)}
                  >
                    <span className="search-warp" aria-hidden="true" />
                    {field ?? (
                      <span className="search-group-title">
                        <TitleMatch title={thread.title} needle={needle} />
                      </span>
                    )}
                    {thread.placement !== 'active' && (
                      <span className="search-placement">
                        {thread.placement === 'backlog' ? 'Backlog' : 'Retired'}
                      </span>
                    )}
                  </Control>
                </ThreadRow>
              );
            })}
            {titleMatches.length > shownTitles.length && (
              <button className="search-more-titles" onClick={() => setAllTitles(true)}>
                {titleMatches.length - shownTitles.length} more
              </button>
            )}
          </section>
        )}
        {shown?.indexing != null && (
          <p className="search-status muted" role="status">
            Indexing history… {Math.round(shown.indexing * 100)}%
          </p>
        )}
        {(failure || shown?.error) && (
          <p className="search-error" role="alert">
            {failure || shown?.error}
          </p>
        )}
        {shown && !shown.error && !groups.length && !titleMatches.length && !asking && (
          <p className="search-status muted">No matches.</p>
        )}
        {shown?.partial && (
          <p className="search-status muted">
            Showing matches from the first {shown.partial.scanned} messages searched; narrow the
            search to see the rest.
          </p>
        )}
        {groups.length > 0 && <h3 className="search-section">Messages</h3>}
        {groups.map(({ thread, ...group }) => {
          const folded = collapsed.has(group.threadId);
          const style = warpStyle(thread);
          const where = `messages/${group.threadId}`;
          const field = renameField(where, thread);
          const title = field ?? <span className="search-group-title">{thread.title}</span>;
          if (!group.hits.length) {
            const index = row++;
            const Control = field ? 'div' : 'button';
            return (
              <ThreadRow
                key={group.threadId}
                thread={thread}
                controls={controls}
                onMenu={() => setMenuRow(where)}
              >
                <Control
                  data-row={index}
                  className="search-thread-only"
                  aria-current={opened === `${group.threadId}/` || undefined}
                  data-active={index === current || undefined}
                  style={style}
                  onClick={field ? undefined : () => open(index)}
                >
                  <span className="search-warp" aria-hidden="true" />
                  {title}
                </Control>
              </ThreadRow>
            );
          }
          const Header = field ? 'div' : 'button';
          return (
            <section key={group.threadId} className="search-group" style={style}>
              <ThreadRow thread={thread} controls={controls} onMenu={() => setMenuRow(where)}>
                <Header
                  className="search-group-header"
                  aria-expanded={field ? undefined : !folded}
                  onClick={
                    field
                      ? undefined
                      : () =>
                          setCollapsed((current) => {
                            const next = new Set(current);
                            if (folded) next.delete(group.threadId);
                            else next.add(group.threadId);
                            return next;
                          })
                  }
                >
                  <span className="caret">{folded ? '▸' : '▾'}</span>
                  <span className="search-warp" aria-hidden="true" />
                  {title}
                  <span className="count" aria-label={`${group.count} matches`}>
                    {group.count}
                  </span>
                </Header>
              </ThreadRow>
              {!folded &&
                group.hits.map((hit) => {
                  const index = row++;
                  return (
                    <button
                      key={hit.itemId}
                      data-row={index}
                      className="search-hit"
                      data-active={index === current || undefined}
                      aria-current={opened === `${group.threadId}/${hit.itemId}` || undefined}
                      onClick={() => {
                        open(index);
                      }}
                    >
                      <span className="search-hit-source">{source(hit)}</span>
                      <span className="search-hit-snippet">
                        <Snippet text={hit.snippet} />
                      </span>
                    </button>
                  );
                })}
              {!folded && group.count > group.hits.length && (
                <p className="search-more muted">
                  {group.count - group.hits.length} more in this thread; narrow the search to see
                  them.
                </p>
              )}
            </section>
          );
        })}
        {partly.length > 0 && (
          <p className="search-status muted">
            {partly.map((host) => hostLabel(host) ?? host.slice(0, 8)).join(', ')}: partly searched
          </p>
        )}
      </div>
    </section>
  );
}
