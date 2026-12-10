import { fetchWhenSubscribed } from './subscribed';
import {
  createContext,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from 'react';
import { listen } from '@tauri-apps/api/event';
import { openFileDialog } from './fileDialog';
import { openWebUrl, safeWebUrl } from './openLink';
import { report } from './report';
import { act, backend } from './api';
import { copyText } from './clipboard';
import { fitTextHeight } from './composerAssist';
import {
  children,
  dayMarkdown,
  dayTitle,
  hue,
  indentPlace,
  outdentPlace,
  outlineKey,
  place,
  rows,
  shiftDate,
  shortDay,
  slot,
  type Place,
} from './dailyOutline';
import { DailyWriter, unsavedDaily, type OpenDaily } from './dailyWriter';
import { pathReference } from './attachmentPreviews';
import { HtmlPreview } from './HtmlPreview';
import { ImagePreview } from './ImagePreview';
import { Markdown } from './Markdown';
import { copyRichSelection } from './richCopy';
import type { QuoteTarget } from './QuoteSelection';
import type { LinkFiles } from './workspace';
import { NeedsYou } from './NeedsYou';
import { useThreadTooltips } from './ThreadTooltip';
import { useDismiss } from './hooks';
import { KeyConfig, imeKey } from './keys';
import type {
  DailyBlock,
  DailyDay,
  DailyFile,
  DailyOp,
  DailyPageSummary,
  DailyPageView,
  NeedsHuman,
  Thread,
  Warp,
} from './types';

/** Inline Markdown, or a time that may name its zone, worth rendering; anything else renders as plain text. */
const MARKUP = /[*_`[\]<>~$\\|#]|https?:\/\/|\d:\d\d/;

/** A time of day in an item or page means its day: local noon of that date, which `Date.parse`
 * reads as local time. `updatedAt` also moves when an item is checked or a result is added. */
const dayTime = (date: string) => `${date}T12:00`;

/** Where the files an item's author links to resolve and open. */
const DailyLinks = createContext<(author: string) => LinkFiles>(() => ({
  host: null,
  openDocument: () => {},
}));

/** Where text selected in an HTML file's preview quotes to: this pane's thread's message box. */
const DailyQuote = createContext<QuoteTarget | undefined>(undefined);
/** Whether Daily is currently visible on screen, so hidden tabs unmount interactive previews. */
const DailyActive = createContext(true);
/** Whether HTML preview page replies are enabled (`config.pageReplies`). */
const DailyPageReplies = createContext(false);

/** What `author` wrote, its file links resolved and opened as in that thread's chat; yours, as in
 * this pane's thread's. */
function DailyMarkdown({ text, at, author }: { text: string; at?: string; author: string }) {
  return <Markdown text={text} at={at} {...useContext(DailyLinks)(author)} />;
}

/** Where the caret goes when a block starts editing. */
type Caret = number | 'end';

interface DailyProps {
  needsHuman?: NeedsHuman[];
  openNeed?(threadId: string, itemId?: string, needId?: string): void;
  /** Where the files a card or item links to resolve and open: from the workspace of the thread
   * that wrote it, or this pane's thread's without one. */
  filesOf(threadId: string): LinkFiles;
  threads: Thread[];
  warps: Warp[];
  /** A day, block, or subpage to open, requested from a thread's pointer. */
  focus?: OpenDaily;
  select(id: string): void;
  fail(error: unknown): void;
  /** Where text selected in an HTML file's preview quotes to; absent with no chat to quote in. */
  quoteTarget?: QuoteTarget;
  /** Whether this Daily view is currently visible; defaults to true. */
  active?: boolean;
  /** Opt-in (`config.pageReplies`) enabling HTML preview `river-pilot.reply` messages. */
  pageReplies?: boolean;
}

/** Daily, its Markdown opening file links as the chat of the thread that wrote each does. */
export function Daily(props: DailyProps) {
  return (
    <DailyLinks value={props.filesOf}>
      <DailyQuote value={props.quoteTarget}>
        <DailyActive value={props.active ?? true}>
          <DailyPageReplies value={props.pageReplies ?? false}>
            <DailyView {...props} />
          </DailyPageReplies>
        </DailyActive>
      </DailyQuote>
    </DailyLinks>
  );
}

function DailyView({
  threads,
  warps,
  focus,
  select,
  fail,
  needsHuman = [],
  openNeed = select,
  filesOf,
}: DailyProps) {
  const keys = useContext(KeyConfig);
  const [date, setDate] = useState<string>();
  const [day, setDay] = useState<DailyDay>();
  const [blocks, setBlocks] = useState<DailyBlock[]>([]);
  const [error, setError] = useState('');
  const [editing, setEditing] = useState<{ id: string; caret: Caret; request: number }>();
  const [highlight, setHighlight] = useState<string>();
  const [page, setPage] = useState<string>();
  const [handled, setHandled] = useState<OpenDaily>();
  const [failure, setFailure] = useState<{ error: unknown }>();
  /** Typed text that could not be saved anywhere, until retried or discarded. */
  const unsaved = useSyncExternalStore(unsavedDaily.subscribe, unsavedDaily.get);
  useEffect(() => {
    if (failure) fail(failure.error);
  }, [failure, fail]);
  // Reads apply only while no write is pending, so a reload never takes
  // back what the user just typed; a skipped reload runs once writes finish.
  const [{ writer, load, target }] = useState(() => {
    const target = {
      date: undefined as string | undefined,
      stale: false,
      /** The day last read, where rescued text goes. */
      shown: '',
    };
    // After a rejected write: show the fresh day with what the user typed on
    // top of it, and let the writer retry at the fresh revisions.
    const recover = (data: DailyDay) => {
      const { drafts, inserts } = writer;
      target.shown = data.date;
      setDay(data);
      setBlocks((current) => {
        const known = new Set(data.blocks.map((block) => block.id));
        return [
          ...data.blocks.map((block) =>
            drafts.has(block.id) ? { ...block, text: drafts.get(block.id)! } : block,
          ),
          ...current.filter((block) => inserts.has(block.id) && !known.has(block.id)),
        ];
      });
      setError('');
      writer.resume(data.blocks);
    };
    const load = (date?: string) => {
      target.date = date;
      void backend<DailyDay>('daily', date ? { date } : {}).then(
        (data) => {
          if (target.date !== date) return;
          if (writer.stalled) {
            recover(data);
            return;
          }
          if (writer.busy) {
            target.stale = true;
            return;
          }
          writer.known(data.blocks);
          target.shown = data.date;
          setDay(data);
          setBlocks(data.blocks);
          setError('');
        },
        (error: unknown) => {
          setError(`Could not load Daily: ${String(error)}`);
          // Writes wait on a fresh read; keep trying until one succeeds.
          if (writer.stalled) setTimeout(() => load(target.date), 3000);
        },
      );
    };
    const writer = new DailyWriter(
      (op) => act({ action: 'daily', op }),
      // A rejected write: show it and reread the day; `load` recovers.
      (error) => {
        setFailure({ error });
        load(target.date);
      },
      () => {
        if (!target.stale) return;
        target.stale = false;
        load(target.date);
      },
      // Text whose item is gone or keeps being rejected becomes a new item
      // at the top of the day, so nothing typed is lost.
      (text) => ({ op: 'insert', date: target.shown, id: crypto.randomUUID(), text }),
      unsavedDaily.add,
    );
    return { writer, load, target };
  });

  useEffect(() => {
    let active = true;
    const stop = listen('river-pilot-daily', () => load(target.date));
    // The session with the core came back: whatever changed meanwhile is
    // unknown, and a load that failed while disconnected gets its retry.
    const resync = listen('river-pilot-resync', () => load(target.date));
    fetchWhenSubscribed(
      [stop, resync],
      () => load(date),
      () => active,
    );
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
      void resync.then((unlisten) => unlisten());
    };
  }, [date, load, target]);

  if (focus && focus !== handled) {
    setHandled(focus);
    setDate(focus.date);
    setPage(focus.page);
    setHighlight(focus.block);
    if (focus.block) setEditing(undefined);
  }

  const send = (op: DailyOp) => writer.op(op);
  const shown = day && (date === undefined || day.date === date) ? day : undefined;

  // A block opened from a pointer scrolls into view once and is seen, like
  // one the user clicks.
  const revealed = useRef<string>(undefined);
  useEffect(() => {
    if (!highlight || !shown || revealed.current === highlight) return;
    const block = shown.blocks.find((item) => item.id === highlight);
    if (!block) return;
    revealed.current = highlight;
    if (block.unread) writer.op({ op: 'seen', block: block.id });
    [...document.querySelectorAll<HTMLElement>('[data-block]')]
      .find((row) => row.dataset.block === highlight)
      ?.scrollIntoView?.({ block: 'center' });
  }, [highlight, shown, writer]);

  const tooltips = useRef<HTMLDivElement>(null);
  useThreadTooltips(tooltips, !!shown && !page);
  if (page)
    return (
      <Subpage
        key={page}
        id={page}
        threads={threads}
        select={select}
        fail={fail}
        back={(target) => {
          setPage(undefined);
          if (target) {
            setDate(target.date);
            setHighlight(target.block);
          }
        }}
      />
    );
  if (!shown) return <p className="document-body muted">{error || 'Loading Daily…'}</p>;

  const today = shown.today;
  const titleOf = (id: string) => threads.find((thread) => thread.id === id)?.title;
  const pages = new Map(shown.pages.map((summary) => [summary.id, summary]));
  const outline = rows(blocks);
  const unread =
    shown.unread -
    shown.blocks.filter(
      (block) => block.unread && !blocks.find((item) => item.id === block.id)?.unread,
    ).length;
  const go = (target: string) => {
    setEditing(undefined);
    setHighlight(undefined);
    setDate(target === today ? undefined : target);
  };
  const edit = (id: string, caret: Caret) =>
    setEditing((current) => ({ id, caret, request: (current?.request ?? 0) + 1 }));
  const seen = (block: DailyBlock) => {
    if (!block.unread) return;
    setBlocks((blocks) =>
      blocks.map((item) => (item.id === block.id ? { ...item, unread: false } : item)),
    );
    send({ op: 'seen', block: block.id });
  };
  const update = (id: string, patch: Partial<DailyBlock>) =>
    setBlocks((blocks) => blocks.map((item) => (item.id === id ? { ...item, ...patch } : item)));
  const insert = (target: Place, text = '') => {
    const id = crypto.randomUUID();
    const now = new Date().toISOString();
    const block: DailyBlock = {
      id,
      date: shown.date,
      parent: target.under,
      position: slot(blocks, id, target),
      text,
      author: 'user',
      createdAt: now,
      updatedAt: now,
      revision: 1,
    };
    setBlocks((blocks) => [...blocks, block]);
    send({
      op: 'insert',
      date: shown.date,
      id,
      under: target.under,
      after: target.after,
      text,
    });
    return id;
  };
  const move = (id: string, target: Place | undefined) => {
    if (!target) return;
    setBlocks((blocks) => place(blocks, id, target));
    send({ op: 'move', block: id, under: target.under, after: target.after });
  };
  const check = (block: DailyBlock, checked: boolean) => {
    update(block.id, { checked, unread: false });
    send({ op: 'check', block: block.id, checked });
  };
  const typed = (block: DailyBlock, text: string) => {
    update(block.id, { text });
    writer.edit(block.id, text);
  };
  const keyed = (
    block: DailyBlock,
    index: number,
    event: ReactKeyboardEvent<HTMLTextAreaElement>,
  ) => {
    if (imeKey(event.nativeEvent)) return;
    const area = event.currentTarget;
    const nested = !!block.parent;
    const action = outlineKey(
      event.nativeEvent,
      {
        start: area.selectionStart,
        end: area.selectionEnd,
        length: area.value.length,
        nested,
      },
      keys,
    );
    if (!action) return;
    event.preventDefault();
    const text = area.value;
    switch (action) {
      case 'split': {
        if (!text && nested) {
          move(block.id, outdentPlace(blocks, block.id));
          return;
        }
        const before = text.slice(0, area.selectionStart);
        const after = text.slice(area.selectionEnd);
        if (after || before !== text) typed(block, before);
        const target: Place = children(blocks, block.id).length
          ? { under: block.id }
          : { under: block.parent, after: block.id };
        edit(insert(target, after), 0);
        return;
      }
      case 'toggle':
        check(block, !block.checked);
        return;
      case 'indent': {
        const target = indentPlace(blocks, block.id);
        move(block.id, target);
        edit(block.id, area.selectionStart);
        return;
      }
      case 'outdent': {
        const target = outdentPlace(blocks, block.id);
        move(block.id, target);
        edit(block.id, area.selectionStart);
        return;
      }
      case 'remove': {
        if (children(blocks, block.id).length) return;
        const previous = outline[index - 1]?.block;
        setBlocks((blocks) => blocks.filter((item) => item.id !== block.id));
        send({ op: 'delete', block: block.id });
        if (previous) edit(previous.id, 'end');
        else setEditing(undefined);
        return;
      }
      case 'previous': {
        const previous = outline[index - 1]?.block;
        if (previous) edit(previous.id, 'end');
        return;
      }
      case 'next': {
        const next = outline[index + 1]?.block;
        if (next) edit(next.id, 0);
        return;
      }
      case 'leave':
        setEditing(undefined);
        area.blur();
        return;
    }
  };
  const remove = (block: DailyBlock) => {
    const doomed = new Set([block.id]);
    for (const row of outline)
      if (row.block.parent && doomed.has(row.block.parent)) doomed.add(row.block.id);
    setBlocks((blocks) => blocks.filter((item) => !doomed.has(item.id)));
    send({ op: 'delete', block: block.id });
  };
  const addPage = (block: DailyBlock) =>
    void act<{ id: string }>({
      action: 'daily',
      op: { op: 'create_page', block: block.id, title: block.text.trim() || 'Untitled' },
    }).then((created) => setPage(created.id), fail);
  const firstUnread = shown.unreadDates.find((item) => item !== shown.date) ?? shown.unreadDates[0];

  return (
    <div className="daily" ref={tooltips}>
      {unsaved.length > 0 && (
        <ul className="daily-unsaved" role="alert" aria-label="Not saved">
          {unsaved.map((text, index) => {
            const remove = () => unsavedDaily.remove(index);
            return (
              <li key={index}>
                <span className="daily-unsaved-text">
                  <strong>Not saved:</strong> {text}
                </span>
                <button
                  onClick={() => {
                    remove();
                    writer.keep(text);
                  }}
                >
                  Try again
                </button>
                <button onClick={remove}>Discard</button>
              </li>
            );
          })}
        </ul>
      )}
      <header className="daily-header">
        <button
          className="daily-icon"
          aria-label="Previous day"
          onClick={() => {
            go(shiftDate(shown.date, -1));
          }}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M10 3L5 8l5 5" />
          </svg>
        </button>
        <h2 className="daily-date">{dayTitle(shown.date, today)}</h2>
        <button
          className="daily-icon"
          aria-label="Next day"
          onClick={() => {
            go(shiftDate(shown.date, 1));
          }}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M6 3l5 5-5 5" />
          </svg>
        </button>
        {shown.date !== today && (
          <button
            className="daily-ghost"
            onClick={() => {
              go(today);
            }}
          >
            Today
          </button>
        )}
        <span className="daily-spacer" />
        {unread > 0 && (
          <button
            className="daily-unread"
            aria-label={`${unread} unread on Daily`}
            title="Show unread"
            onClick={() => {
              if (firstUnread) go(firstUnread);
            }}
          >
            {unread} unread
          </button>
        )}
        <Menu label="Daily actions">
          {(close) => (
            <button
              role="menuitem"
              onClick={() => {
                close();
                void copyText(dayMarkdown(shown.date, blocks)).catch(fail);
              }}
            >
              Copy as Markdown
            </button>
          )}
        </Menu>
      </header>
      {error && <p role="alert">{error}</p>}
      {shown.date === today && (
        <NeedsYou
          needs={needsHuman}
          threads={threads}
          warps={warps}
          openThread={openNeed}
          filesOf={filesOf}
          fail={fail}
        />
      )}
      <ul className="daily-outline" aria-label={`Daily for ${shown.date}`}>
        {outline.map(({ block, depth }, index) => (
          <BlockRow
            key={block.id}
            block={block}
            depth={depth}
            page={block.page ? pages.get(block.page) : undefined}
            author={
              block.author === 'user'
                ? undefined
                : { id: block.author, title: titleOf(block.author) }
            }
            editing={editing?.id === block.id ? editing : undefined}
            highlighted={highlight === block.id}
            edit={(caret) => {
              seen(block);
              edit(block.id, caret);
            }}
            stop={() => setEditing((current) => (current?.id === block.id ? undefined : current))}
            typed={(text) => typed(block, text)}
            keyed={(event) => keyed(block, index, event)}
            check={(checked) => check(block, checked)}
            go={go}
            select={select}
            openPage={() => {
              seen(block);
              if (block.page) setPage(block.page);
              else addPage(block);
            }}
            remove={() => remove(block)}
          />
        ))}
        {outline.length === 0 && (
          <li className="daily-row daily-placeholder" style={{ '--depth': 0 } as CSSProperties}>
            <span className="daily-marker" aria-hidden="true">
              <input type="checkbox" disabled tabIndex={-1} />
            </span>
            <textarea
              className="daily-text"
              aria-label="New item"
              placeholder="What do you want to do today?"
              rows={1}
              value=""
              onChange={(event) => edit(insert({}, event.target.value), event.target.value.length)}
            />
          </li>
        )}
      </ul>
    </div>
  );
}

function BlockRow({
  block,
  depth,
  page,
  author,
  editing,
  highlighted,
  edit,
  stop,
  typed,
  keyed,
  check,
  go,
  select,
  openPage,
  remove,
}: {
  block: DailyBlock;
  depth: number;
  page?: DailyPageSummary;
  author?: { id: string; title?: string };
  editing?: { caret: Caret; request: number };
  highlighted: boolean;
  edit(caret: Caret): void;
  stop(): void;
  typed(text: string): void;
  keyed(event: ReactKeyboardEvent<HTMLTextAreaElement>): void;
  check(checked: boolean): void;
  go(date: string): void;
  select(id: string): void;
  openPage(): void;
  remove(): void;
}) {
  const area = useRef<HTMLTextAreaElement>(null);
  useLayoutEffect(() => {
    const element = area.current;
    if (!element) return;
    fitTextHeight(element, 0, '0');
  });
  useLayoutEffect(() => {
    const element = area.current;
    if (!editing || !element) return;
    element.focus();
    const caret = editing.caret === 'end' ? element.value.length : editing.caret;
    element.setSelectionRange(caret, caret);
  }, [editing?.request, editing?.caret, editing]);
  const classes = [
    'daily-row',
    block.checked ? 'checked' : '',
    block.carriedTo ? 'carried' : '',
    block.unread ? 'unread' : '',
    highlighted ? 'highlighted' : '',
  ]
    .filter(Boolean)
    .join(' ');
  return (
    <li className={classes} data-block={block.id} style={{ '--depth': depth } as CSSProperties}>
      <span className="daily-marker">
        <input
          type="checkbox"
          aria-label={block.checked ? 'Uncheck' : 'Check'}
          checked={!!block.checked}
          onChange={(event) => check(event.target.checked)}
        />
      </span>
      {editing ? (
        <textarea
          ref={area}
          className="daily-text"
          aria-label="Item"
          rows={1}
          value={block.text}
          onChange={(event) => typed(event.target.value)}
          onKeyDown={keyed}
          onBlur={() =>
            // Moving a block in the outline can blur it for a moment; stop
            // editing only if focus really went elsewhere.
            requestAnimationFrame(() => {
              if (document.activeElement !== area.current) stop();
            })
          }
        />
      ) : (
        <div
          className="daily-text daily-rendered"
          role="textbox"
          tabIndex={0}
          aria-label="Item"
          // Links and buttons inside the rendered text keep their own clicks
          // and focus; only the row itself opens the item for editing.
          onClick={(event) => {
            if ((event.target as HTMLElement).closest('a, button')) return;
            edit('end');
          }}
          onFocus={(event) => {
            if (event.target === event.currentTarget) edit('end');
          }}
        >
          {!block.text ? (
            <span className="muted"> </span>
          ) : MARKUP.test(block.text) ? (
            <DailyMarkdown text={block.text} at={dayTime(block.date)} author={block.author} />
          ) : (
            block.text
          )}
        </div>
      )}
      <span className="daily-meta">
        {block.carriedFrom && (
          <button
            className="daily-link"
            title="Carried over from this day"
            onClick={() => {
              go(block.carriedFrom!.date);
            }}
          >
            ↩ {shortDay(block.carriedFrom.date)}
          </button>
        )}
        {block.carriedTo && (
          <button
            className="daily-link"
            title="Carried over to this day"
            onClick={() => {
              go(block.carriedTo!);
            }}
          >
            → {shortDay(block.carriedTo)}
          </button>
        )}
        {page && (
          <button
            className={`daily-page-link${page.unread ? ' unread' : ''}`}
            title="Open subpage"
            onClick={() => {
              openPage();
            }}
          >
            {page.title}
            {page.results > 0 && <span className="muted"> · {page.results}</span>}
          </button>
        )}
        {author && <ThreadMarker id={author.id} title={author.title} select={select} />}
        {block.unread && <span className="daily-unread-dot" aria-label="Unread" />}
        <Menu label="Item actions" className="daily-row-menu">
          {(close) => (
            <>
              <button
                role="menuitem"
                onClick={() => {
                  close();
                  openPage();
                }}
              >
                {page ? 'Open subpage' : 'Add subpage'}
              </button>
              <button
                role="menuitem"
                className="danger"
                onClick={() => {
                  close();
                  remove();
                }}
              >
                Delete
              </button>
            </>
          )}
        </Menu>
      </span>
    </li>
  );
}

/** The thread that wrote something: a small colored initial that opens it. */
export function ThreadMarker({
  id,
  title,
  select,
}: {
  id: string;
  title?: string;
  select(id: string): void;
}) {
  const name = title ?? 'A thread';
  return (
    <button
      className="daily-author"
      style={{ '--hue': hue(id) } as CSSProperties}
      title={`Written by ${name}`}
      aria-label={`Written by ${name}`}
      onClick={() => {
        select(id);
      }}
    >
      {name.trim().charAt(0).toUpperCase() || '?'}
    </button>
  );
}

function Menu({
  label,
  className,
  children,
}: {
  label: string;
  className?: string;
  children(close: () => void): ReactNode;
}) {
  const [shown, setShown] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(shown, ref, () => setShown(false));
  return (
    <div className={`daily-menu ${className ?? ''}${shown ? ' open' : ''}`} ref={ref}>
      <button
        className="daily-icon"
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={shown}
        onClick={() => {
          setShown(!shown);
        }}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <circle cx="3.5" cy="8" r="1.2" />
          <circle cx="8" cy="8" r="1.2" />
          <circle cx="12.5" cy="8" r="1.2" />
        </svg>
      </button>
      {shown && (
        <div className="daily-menu-items" role="menu">
          {children(() => setShown(false))}
        </div>
      )}
    </div>
  );
}

function Subpage({
  id,
  threads,
  select,
  fail,
  back,
}: {
  id: string;
  threads: Thread[];
  select(id: string): void;
  fail(error: unknown): void;
  back(target?: { date: string; block: string }): void;
}) {
  const [view, setView] = useState<DailyPageView>();
  const [error, setError] = useState('');
  const [editing, setEditing] = useState<{ title: string; body: string; revision: number }>();
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const marked = useRef(false);

  useEffect(() => {
    let active = true;
    const load = () =>
      backend<DailyPageView>('daily', { page: id }).then(
        (data) => {
          if (!active) return;
          setView(data);
          setError('');
          if (data.page.unread && !marked.current) {
            marked.current = true;
            void act({ action: 'daily', op: { op: 'seen', page: id } }).catch(fail);
          }
        },
        (error: unknown) => active && setError(`Could not load the subpage: ${String(error)}`),
      );
    const stop = listen('river-pilot-daily', () => void load());
    const resync = listen('river-pilot-resync', () => void load());
    fetchWhenSubscribed(
      [stop, resync],
      () => void load(),
      () => active,
    );
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
      void resync.then((unlisten) => unlisten());
    };
  }, [id, fail]);

  const run = (op: DailyOp, done?: () => void) => {
    setBusy(true);
    void act({ action: 'daily', op })
      .then(() => done?.(), fail)
      .finally(() => setBusy(false));
  };
  const titleOf = (author: string) => threads.find((thread) => thread.id === author)?.title;
  const byline = (author: string) =>
    author === 'user' ? (
      <span>You</span>
    ) : (
      <ThreadMarker id={author} title={titleOf(author)} select={select} />
    );
  const header = (
    <header className="daily-header">
      <button
        className="daily-ghost"
        onClick={() => {
          back(view?.block && { date: view.block.date, block: view.block.id });
        }}
      >
        ← {view?.block ? shortDay(view.block.date) : 'Daily'}
      </button>
      <span className="daily-spacer" />
      {view && (
        <Menu label="Subpage actions">
          {(close) => (
            <>
              <button
                role="menuitem"
                onClick={() => {
                  close();
                  setEditing({
                    title: view.page.title,
                    body: view.page.body,
                    revision: view.page.revision,
                  });
                }}
              >
                Edit
              </button>
              <button
                role="menuitem"
                onClick={() => {
                  close();
                  void openFileDialog({ multiple: false, title: 'Attach file' }).then((path) => {
                    if (path) run({ op: 'attach', page: id, path });
                  }, fail);
                }}
              >
                Attach file…
              </button>
            </>
          )}
        </Menu>
      )}
    </header>
  );
  if (!view)
    return (
      <div className="daily">
        {header}
        <p className="document-body muted">{error || 'Loading…'}</p>
      </div>
    );
  const { page, files } = view;
  const resultFiles = new Set(page.results.flatMap((result) => result.files ?? []));
  const fileById = (file: string) => files.find((item) => item.id === file);
  return (
    <div className="daily">
      {header}
      <article className="daily-subpage">
        {editing ? (
          <form
            className="daily-edit"
            onSubmit={(event) => {
              event.preventDefault();
              run(
                {
                  op: 'update_page',
                  page: id,
                  revision: editing.revision,
                  title: editing.title,
                  body: editing.body,
                },
                () => setEditing(undefined),
              );
            }}
          >
            <input
              aria-label="Subpage title"
              value={editing.title}
              onChange={(event) => setEditing({ ...editing, title: event.target.value })}
            />
            <textarea
              aria-label="Subpage body"
              rows={10}
              value={editing.body}
              onChange={(event) => setEditing({ ...editing, body: event.target.value })}
            />
            <div className="daily-edit-actions">
              <button type="button" className="daily-ghost" onClick={() => setEditing(undefined)}>
                Cancel
              </button>
              <button type="submit" className="primary" disabled={busy}>
                Save
              </button>
            </div>
          </form>
        ) : (
          <>
            <h2>{page.title}</h2>
            <p className="daily-byline muted">
              {byline(page.author)}
              <span>{new Date(page.createdAt).toLocaleString()}</span>
            </p>
            {page.body && (
              <div className="daily-body" onCopy={copyRichSelection}>
                <DailyMarkdown text={page.body} at={dayTime(page.date)} author={page.author} />
              </div>
            )}
          </>
        )}
        {files.some((file) => !resultFiles.has(file.id)) && (
          <section className="daily-section">
            <h3>Files</h3>
            {files
              .filter((file) => !resultFiles.has(file.id))
              .map((file) => (
                <FileView key={file.id} file={file} />
              ))}
          </section>
        )}
        <section className="daily-section" onCopy={copyRichSelection}>
          <h3>Results</h3>
          {page.results.length === 0 && <p className="muted">No results yet.</p>}
          <ol className="daily-results">
            {page.results.map((result, index) => (
              <li key={`${result.at}-${index}`}>
                <p className="daily-byline">
                  {byline(result.author)}
                  <span className="muted">{new Date(result.at).toLocaleString()}</span>
                </p>
                <DailyMarkdown text={result.text} at={result.at} author={result.author} />
                {(result.files ?? []).map((file) => {
                  const stored = fileById(file);
                  return stored ? <FileView key={file} file={stored} /> : null;
                })}
              </li>
            ))}
          </ol>
          <form
            className="daily-note"
            onSubmit={(event) => {
              event.preventDefault();
              if (note.trim())
                run({ op: 'result', page: id, text: note.trim() }, () => setNote(''));
            }}
          >
            <input
              aria-label="Add a note"
              placeholder="Add a note…"
              value={note}
              onChange={(event) => setNote(event.target.value)}
            />
          </form>
        </section>
      </article>
    </div>
  );
}

const KIND_LABEL: Record<DailyFile['kind'], string> = {
  image: 'IMG',
  html: 'HTML',
  markdown: 'MD',
  text: 'TXT',
  other: 'FILE',
  link: 'URL',
};

/**
 * A stored file as a compact row. Images show a thumbnail; HTML, Markdown,
 * and text expand into a bounded preview; links open in the browser.
 */
export function FileView({ file }: { file: DailyFile }) {
  const quoteTarget = useContext(DailyQuote);
  const dailyActive = useContext(DailyActive);
  const pageReplies = useContext(DailyPageReplies);
  const [expanded, setExpanded] = useState(false);
  const [text, setText] = useState<{ id: string; value?: string; error?: string }>();
  const textual = file.kind === 'html' || file.kind === 'markdown' || file.kind === 'text';
  useEffect(() => {
    if (!textual || !expanded) return;
    let active = true;
    backend<string>('daily_file_text', { file: file.id }).then(
      (value) => active && setText({ id: file.id, value }),
      (error: unknown) => active && setText({ id: file.id, error: String(error) }),
    );
    return () => {
      active = false;
    };
  }, [file.id, textual, expanded]);
  const loaded = text?.id === file.id ? text : undefined;
  const linkUrl = file.kind === 'link' ? safeWebUrl(file.url) : undefined;
  const name = linkUrl ? (
    <a
      href={linkUrl}
      rel="noopener noreferrer"
      title={linkUrl}
      onClick={(event) => {
        event.preventDefault();
        void openWebUrl(linkUrl).catch((error: unknown) => void report(error));
      }}
    >
      {file.name}
    </a>
  ) : textual ? (
    <button
      type="button"
      className="daily-file-name"
      aria-expanded={expanded}
      onClick={() => {
        setExpanded(!expanded);
      }}
    >
      {file.name}
    </button>
  ) : (
    <span className="daily-file-name" title={file.path}>
      {file.name}
    </span>
  );
  return (
    <figure className={`daily-file daily-file-${file.kind}`}>
      <figcaption>
        <span className="daily-file-kind">{KIND_LABEL[file.kind]}</span>
        {name}
        {file.kind !== 'link' && <span className="muted">{formatSize(file.size)}</span>}
      </figcaption>
      {file.kind === 'image' && file.path && (
        <ImagePreview src={pathReference(file.path)} alt={file.name} name={file.name} host={null} />
      )}
      {expanded && (
        <div
          className="daily-file-preview"
          onCopy={file.kind === 'markdown' ? copyRichSelection : undefined}
        >
          {loaded?.error && <p role="alert">{loaded.error}</p>}
          {!loaded && <p className="muted">Loading…</p>}
          {file.kind === 'html' && dailyActive && loaded?.value !== undefined && (
            <HtmlPreview
              html={loaded.value}
              name={file.name}
              path={file.path ?? file.name}
              resolvedPath={file.path ?? `daily:${file.id}`}
              host={null}
              quoteTarget={quoteTarget}
              pageReplies={pageReplies}
            />
          )}
          {file.kind === 'markdown' && loaded?.value !== undefined && (
            <Markdown text={loaded.value} />
          )}
          {file.kind === 'text' && loaded?.value !== undefined && <pre>{loaded.value}</pre>}
        </div>
      )}
    </figure>
  );
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
