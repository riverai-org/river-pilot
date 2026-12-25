import {
  memo,
  useEffect,
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from 'react';
import { findPattern, findSession, type FindOptions, type FindStatus } from './findInChat';
import { getFrameFind } from './frameFind';
import { claimEscape, useEscapeOverlay } from './hooks';
import { imeKey } from './keys';
import { report } from './report';

/** Opens the find bar of the chat showing the thread the event's detail names. */
export const FIND_IN_CHAT = 'river-pilot-find-in-chat';

/** Imperative handle for opening, closing, or inspecting a `ChatFind` bar directly. */
export interface ChatFindHandle {
  open(): void;
  close(restoreFocus?: boolean): void;
  state(): { query: string; matchCase: boolean; regex: boolean };
}

/** Whether a find bar's own field has the keyboard, not one of its other controls. */
export function findFieldFocused(scope?: string) {
  return !!document.activeElement?.matches(
    scope ? `${scope} .chat-find input[type="text"]` : '.chat-find input[type="text"]',
  );
}

/** How long the transcript must change before the matches are searched again. */
const REFRESH_MS = 250;
const OPTIONS_KEY = 'river-pilot:chat-find-options';

function savedOptions(): FindOptions {
  try {
    const saved = JSON.parse(localStorage.getItem(OPTIONS_KEY) ?? '{}') as Partial<FindOptions>;
    return { regex: saved.regex === true, matchCase: saved.matchCase === true };
  } catch {
    return { regex: false, matchCase: false };
  }
}

/** How far down the find bar reaches over the top of `viewport`. */
function cover(viewport: HTMLElement, bar: HTMLElement | null): number {
  return bar
    ? Math.max(0, bar.getBoundingClientRect().bottom - viewport.getBoundingClientRect().top)
    : 0;
}

/**
 * The find bar over a chat's transcript. `find_in_chat` (⌘F) opens it; it
 * marks every match of its text, or of its regular expression, in the
 * messages on screen, and follows the transcript as it changes. Enter and
 * Shift+Enter move between matches; Escape closes it.
 */
export const ChatFind = memo(function ChatFind({
  threadId,
  viewport,
  content,
  frame,
  handle,
  label = 'Find in conversation',
  active = true,
  overSheet = false,
  targetKey,
  onOpenChange,
  onSearch,
}: {
  threadId: string;
  viewport: RefObject<HTMLElement | null>;
  content: RefObject<HTMLElement | null>;
  /** Sandboxed preview iframe searched via `frameFind` instead of DOM nodes. */
  frame?: RefObject<HTMLIFrameElement | null>;
  handle?: RefObject<ChatFindHandle | null>;
  label?: string;
  active?: boolean;
  overSheet?: boolean;
  targetKey?: string;
  onOpenChange?: (open: boolean) => void;
  /** Told whether the bar is open with a query, so the transcript can load what it has not. */
  onSearch?: (searching: boolean) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const searching = open && !!query;
  useEffect(() => {
    onSearch?.(searching);
  }, [onSearch, searching]);
  const [options, setOptions] = useState(savedOptions);
  const [result, setResult] = useState<{
    pattern: RegExp;
    targetKey: string | undefined;
    status: FindStatus;
  }>();
  // Bumped when the transcript changed under the open bar.
  const [revision, setRevision] = useState(0);
  const [session] = useState(findSession);
  const bar = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const statusId = useId();
  const pattern = useMemo(() => {
    if (!query) return undefined;
    try {
      return findPattern(query, options);
    } catch (error) {
      return error instanceof Error ? error : new Error(String(error));
    }
  }, [query, options]);
  const status: FindStatus | undefined =
    pattern instanceof Error
      ? { error: pattern.message }
      : result && result.pattern === pattern && result.targetKey === targetKey
        ? result.status
        : undefined;

  const close = (restoreFocus = true) => {
    setOpen(false);
    const target = returnFocus.current;
    returnFocus.current = null;
    if (restoreFocus && target?.isConnected) target.focus({ preventScroll: true });
  };

  // Keep the latest handler in a layout-updated ref rather than `useEffectEvent`:
  // React 19.2 skips flushing `useEffectEvent` updates on `SimpleMemoComponent`
  // (`memo` without a custom comparator), leaving `open` stuck at `false`.
  const showRef = useRef<() => void>(() => {});
  const closeRef = useRef<(restoreFocus?: boolean) => void>(() => {});
  const stateRef = useRef({ query, matchCase: options.matchCase, regex: options.regex });
  useLayoutEffect(() => {
    showRef.current = () => {
      if (open) {
        input.current?.focus();
        input.current?.select();
        return;
      }
      returnFocus.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      setOpen(true);
    };
    closeRef.current = close;
    stateRef.current = { query, matchCase: options.matchCase, regex: options.regex };
  });
  useImperativeHandle(
    handle,
    () => ({
      open: () => showRef.current(),
      close: (restoreFocus = false) => closeRef.current(restoreFocus),
      state: () => stateRef.current,
    }),
    [],
  );
  useEffect(() => {
    if (handle) return;
    const opened = (event: Event) => {
      if ((event as CustomEvent<string>).detail === threadId) showRef.current();
    };
    window.addEventListener(FIND_IN_CHAT, opened);
    return () => window.removeEventListener(FIND_IN_CHAT, opened);
  }, [threadId, handle]);
  useEffect(() => {
    onOpenChange?.(open);
  }, [open, onOpenChange]);
  useLayoutEffect(() => {
    if (!open) return;
    input.current?.focus();
    input.current?.select();
  }, [open]);
  useEffect(() => () => session.dispose(), [session]);

  // The transcript streams and grows while the bar is open: search it again
  // once it has changed, at most every REFRESH_MS, rereading and searching
  // only the rows that changed. A row clips its content while its height
  // animates (`data-resizing`), so the end of an animation counts as a
  // change too. A resize, a scroll inside the chat (an output scrolling on
  // its own), or a new class or style moves the matches without changing
  // their text: search again to place them anew. Around the rows, any attribute but `style` can restyle
  // them through a selector; an inline style there sizes only its own
  // element, which moves the rows themselves. Only the matches near what the
  // chat shows are marked, so its own scrolling moves them.
  useEffect(() => {
    const targetFrame = frame?.current;
    if (!open || !active || !targetFrame) return;
    return () => {
      getFrameFind(targetFrame)?.clear();
    };
  }, [open, active, frame, targetKey]);

  useEffect(() => {
    const root = content.current;
    const scroller = viewport.current;
    if (!open || !active || frame?.current || !root || !scroller) {
      session.clear();
      return;
    }
    let timer = 0;
    let frameHandle = 0;
    const refresh = () => {
      timer ||= window.setTimeout(() => {
        timer = 0;
        setRevision((current) => current + 1);
      }, REFRESH_MS);
    };
    const resized = new ResizeObserver(refresh);
    resized.observe(root);
    // A taller chat shows more of the same content, at the same scroll.
    resized.observe(scroller);
    const scrolled = (event: Event) => {
      if (event.target !== scroller) {
        if (event.target instanceof Node) session.moved(root, event.target);
        return refresh();
      }
      frameHandle ||= requestAnimationFrame(() => {
        frameHandle = 0;
        session.scrolled();
      });
    };
    scroller.addEventListener('scroll', scrolled, { capture: true, passive: true });
    const observer = new MutationObserver((records) => {
      const edits = records.filter((record) => {
        if (record.attributeName !== 'class' && record.attributeName !== 'style') return true;
        session.moved(root, record.target);
        return false;
      });
      if (edits.length) session.changed(root, edits);
      refresh();
    });
    observer.observe(root, {
      childList: true,
      subtree: true,
      characterData: true,
      attributes: true,
      attributeFilter: ['open', 'hidden', 'data-resizing', 'class', 'style'],
    });
    const restyled = new MutationObserver((records) => {
      if (records.every((record) => record.attributeName === 'style')) return;
      session.restyled();
      refresh();
    });
    for (let around: Element | null = root; around; around = around.parentElement) {
      restyled.observe(around, { attributes: true });
      if (around === scroller) break;
    }
    return () => {
      observer.disconnect();
      restyled.disconnect();
      resized.disconnect();
      scroller.removeEventListener('scroll', scrolled, { capture: true });
      window.clearTimeout(timer);
      cancelAnimationFrame(frameHandle);
      session.forget();
      session.clear();
    };
  }, [open, active, content, viewport, frame, targetKey, session]);

  useEffect(() => {
    const targetFrame = frame?.current;
    if (targetFrame) {
      session.clear();
      const controller = getFrameFind(targetFrame);
      if (!open || !active || !controller || !(pattern instanceof RegExp)) {
        controller?.clear();
        return;
      }
      let live = true;
      const cancel = controller.search(
        query,
        options,
        pattern,
        { cover: cover(targetFrame, bar.current) },
        (nextStatus) => {
          if (live) setResult({ pattern, targetKey, status: nextStatus });
        },
      );
      return () => {
        live = false;
        cancel();
      };
    }
    const root = content.current;
    const scroller = viewport.current;
    if (!open || !active || !root || !scroller || !(pattern instanceof RegExp)) {
      session.clear();
      return;
    }
    let live = true;
    session
      .search(root, pattern, { viewport: scroller, cover: () => cover(scroller, bar.current) })
      .then(
        (status) => {
          if (live && status) setResult({ pattern, targetKey, status });
        },
        (error: unknown) => {
          if (!live) return;
          setResult({ pattern, targetKey, status: { error: 'Find failed' } });
          void report(error);
        },
      );
    return () => {
      live = false;
    };
  }, [
    open,
    active,
    query,
    options,
    pattern,
    revision,
    content,
    viewport,
    frame,
    targetKey,
    session,
  ]);

  const found = status && 'count' in status && status.count > 0 ? status : undefined;
  const step = (delta: number) => {
    if (!found || !(pattern instanceof RegExp)) return;
    const targetFrame = frame?.current;
    if (targetFrame) {
      getFrameFind(targetFrame)?.step(delta, { cover: cover(targetFrame, bar.current) });
      return;
    }
    const scroller = viewport.current;
    if (!scroller) return;
    const current = session.step(delta, {
      viewport: scroller,
      cover: () => cover(scroller, bar.current),
    });
    if (current !== undefined) setResult({ pattern, targetKey, status: { ...found, current } });
  };
  const toggle = (option: keyof FindOptions) => {
    const next = { ...options, [option]: !options[option] };
    setOptions(next);
    localStorage.setItem(OPTIONS_KEY, JSON.stringify(next));
  };

  useEscapeOverlay(open && active && overSheet);

  // Escape closes the bar from anywhere in its pane, or with the focus on
  // no element in the pane that holds the selection, unless a text field
  // that may want Escape holds the focus.
  useEffect(() => {
    if (!open || !active) return;
    const escape = (event: KeyboardEvent) => {
      if (
        event.key !== 'Escape' ||
        bar.current?.closest('[inert]') ||
        document.querySelector('dialog[open]')
      )
        return;
      const target = event.target instanceof Element ? event.target : null;
      const pane = bar.current?.closest('.thread-pane, .document-pane');
      const activeSurface =
        bar.current?.closest<HTMLElement>('[data-active-surface]')?.dataset.activeSurface;
      const chatOpen = !!document.querySelector('.conversation:not([inert]) .chat-find');
      const workspaceOpen = !!document.querySelector('.document-pane .chat-find');
      const here =
        target === null || target === document.body || target === document.documentElement
          ? pane?.matches('.thread-pane')
            ? pane.hasAttribute('data-focused') && !(workspaceOpen && activeSurface === 'workspace')
            : pane?.matches('.document-pane')
              ? !(chatOpen && activeSurface === 'chat')
              : true
          : !!target && !!pane?.contains(target);
      if (
        here &&
        !target?.closest(
          'input, textarea, select, [contenteditable]:not([contenteditable="false"])',
        ) &&
        claimEscape(event)
      )
        close();
    };
    window.addEventListener('keydown', escape);
    return () => window.removeEventListener('keydown', escape);
  });

  if (!open || !active) return null;
  const error = status && 'error' in status ? status.error : undefined;
  return (
    <div
      ref={bar}
      className="chat-find"
      role="search"
      aria-label={label}
      data-find-skip=""
      // A press on a button keeps the focus in the input, as a browser's find bar does.
      onMouseDown={(event) => {
        if ((event.target as Element).closest('button')) event.preventDefault();
      }}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && claimEscape(event.nativeEvent)) close();
        else if (
          event.key === 'Enter' &&
          event.target === input.current &&
          !imeKey(event.nativeEvent)
        ) {
          event.preventDefault();
          step(event.shiftKey ? -1 : 1);
        }
      }}
    >
      <input
        ref={input}
        type="text"
        aria-label={label}
        aria-describedby={statusId}
        aria-invalid={error ? true : undefined}
        placeholder={options.regex ? 'Find a regular expression' : 'Find'}
        spellCheck={false}
        autoComplete="off"
        autoCorrect="off"
        autoCapitalize="off"
        value={query}
        onChange={(event) => setQuery(event.target.value)}
      />
      <span
        id={statusId}
        className="chat-find-status"
        role="status"
        data-error={error ? '' : undefined}
        title={error}
      >
        {error
          ? pattern instanceof Error
            ? 'Invalid pattern'
            : error
          : status && 'count' in status
            ? status.count
              ? `${status.current + 1} of ${status.count}${status.more ? '+' : ''}`
              : status.more
                ? '0+ results'
                : 'No results'
            : ''}
      </span>
      <button
        type="button"
        className="chat-find-option"
        aria-label="Match case"
        title="Match case"
        aria-pressed={options.matchCase}
        onClick={() => {
          toggle('matchCase');
        }}
      >
        Aa
      </button>
      <button
        type="button"
        className="chat-find-option chat-find-regex"
        aria-label="Use regular expression"
        title="Use regular expression"
        aria-pressed={options.regex}
        onClick={() => {
          toggle('regex');
        }}
      >
        .*
      </button>
      <button
        type="button"
        aria-label="Previous match"
        title="Previous match (⇧↵)"
        disabled={!found}
        onClick={() => {
          step(-1);
        }}
      >
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path
            d="m4 10 4-4 4 4"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </button>
      <button
        type="button"
        aria-label="Next match"
        title="Next match (↵)"
        disabled={!found}
        onClick={() => {
          step(1);
        }}
      >
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path
            d="m4 6 4 4 4-4"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </button>
      <button type="button" aria-label="Close find" title="Close (Esc)" onClick={() => close()}>
        <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
          <path
            d="m4 4 8 8m0-8-8 8"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
          />
        </svg>
      </button>
    </div>
  );
});
