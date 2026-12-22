import {
  memo,
  useContext,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  type RefObject,
} from 'react';
import { KeyConfig, label, resolve } from './keys';
import { ranVia, trackCommand } from './usage';
import type { Config } from './types';

const SIZE = 28;
const GAP = 6;
const EDGE = 4;

const QUOTE_IN_MESSAGE = 'river-pilot-quote-in-message';
const INSERT_IN_MESSAGE = 'river-pilot-insert-in-message';
/**
 * A `QUOTE_IN_MESSAGE` request: text selected outside a transcript, for the
 * message box of the thread the workspace pane shows. A chat showing another
 * thread ignores it.
 */
type QuoteRequest = { text: string; threadId: string };

export function quoteSelectionClicked(run: () => void) {
  run();
}

export function rememberSelectionClicked(run: () => void) {
  run();
}

/** Asks the chat showing `threadId` to quote `text` in its message box. */
export function quoteInMessage(threadId: string, text: string) {
  window.dispatchEvent(
    new CustomEvent(QUOTE_IN_MESSAGE, { detail: { text, threadId } satisfies QuoteRequest }),
  );
}

/** Asks the chat showing `threadId` to insert `text` (such as a brief reference) into its message box. */
export function insertInMessage(threadId: string, text: string) {
  window.dispatchEvent(
    new CustomEvent(INSERT_IN_MESSAGE, { detail: { text, threadId } satisfies QuoteRequest }),
  );
}

/**
 * The thread whose message box a document quotes into, and whether that
 * box takes no edits right now, which offers no quote, as in the transcript.
 */
export type QuoteTarget = { threadId: string; locked: boolean };

/** The quote button over text selected in a rendered document; none without a `target`. */
export function DocumentQuote({
  scroller,
  target,
}: {
  scroller: RefObject<HTMLElement | null>;
  target?: QuoteTarget;
}) {
  if (!target) return null;
  return (
    <QuoteSelection
      scroller={scroller}
      quote={(text) => quoteInMessage(target.threadId, text)}
      disabled={target.locked}
    />
  );
}

/**
 * Quotes the text selected in a sandboxed `river-pilot-page:` HTML preview in
 * `target`'s message box when `event` is the `quote_selection` shortcut, as
 * the shortcut quotes a rendered document's selection (`DocumentQuote`);
 * returns whether it did. The preview runs in an opaque cross-origin frame,
 * so `selection` is observed from an isolated WebKit script world
 * (`page_preview.rs`) and `clear` asks that world to clear the selection.
 */
export function quotePreviewSelection(
  keys: Config,
  event: KeyboardEvent,
  selection: string,
  clear: () => void,
  target: QuoteTarget | undefined,
): boolean {
  if (!target || target.locked || event.defaultPrevented) return false;
  if (resolve(keys, event)?.action !== 'quote_selection') return false;
  if (!selection.trim()) return false;
  event.preventDefault();
  trackCommand('quote_selection', ranVia(event));
  clear();
  quoteInMessage(target.threadId, selection);
  return true;
}

/** Gives `quote` the text of each `quoteInMessage` request for `threadId`. */
export function useQuoteRequests(threadId: string, quote: (text: string) => void) {
  const take = useEffectEvent((request: QuoteRequest) => {
    if (request.threadId === threadId) quote(request.text);
  });
  useEffect(() => {
    const listener = (event: Event) => take((event as CustomEvent<QuoteRequest>).detail);
    window.addEventListener(QUOTE_IN_MESSAGE, listener);
    return () => window.removeEventListener(QUOTE_IN_MESSAGE, listener);
  }, []);
}

/** Gives `insert` the text of each `insertInMessage` request for `threadId`. */
export function useInsertRequests(threadId: string, insert: (text: string) => void) {
  const take = useEffectEvent((request: QuoteRequest) => {
    if (request.threadId === threadId) insert(request.text);
  });
  useEffect(() => {
    const listener = (event: Event) => take((event as CustomEvent<QuoteRequest>).detail);
    window.addEventListener(INSERT_IN_MESSAGE, listener);
    return () => window.removeEventListener(INSERT_IN_MESSAGE, listener);
  }, []);
}

/**
 * The text that appends `selected` to `draft` as a Markdown quote starting on
 * its own line. An empty line follows the quote, so a reply typed after it
 * stays outside the quote.
 */
export function quoteText(draft: string, selected: string): string {
  const quote = selected
    .replace(/\r\n?/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim()
    .split('\n')
    .map((line) => (line.trim() ? `> ${line.trimEnd()}` : '>'))
    .join('\n');
  const separator = !draft || draft.endsWith('\n') ? '' : '\n';
  return `${separator}${quote}\n\n`;
}

/**
 * A small button above text selected in `scroller`, a transcript or a
 * rendered document; pressing it, or the `quote_selection` shortcut, gives
 * the selected text to `quote`. It appears once a pointer selection is
 * finished, sits over the start of the selection, and follows the selection
 * as `scroller` scrolls. Its layer fills the nearest positioned ancestor,
 * which must hold `scroller`.
 */
export const QuoteSelection = memo(function QuoteSelection({
  scroller,
  quote,
  remember,
  disabled = false,
}: {
  scroller: RefObject<HTMLElement | null>;
  quote(text: string): void;
  /**
   * Offers to remember the selected text as a memory, with the id of the
   * message it was selected in; absent while memory is off.
   */
  remember?(text: string, itemId: string): void;
  disabled?: boolean;
}) {
  const keys = useContext(KeyConfig);
  const layer = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const rememberButton = useRef<HTMLButtonElement>(null);
  /** Where the buttons go, and the one message the selection lies in, if one. */
  const [spot, setSpot] = useState<{ left: number; top: number; item?: string }>();
  useEffect(() => {
    const viewport = scroller.current;
    const frame = layer.current;
    if (!viewport || !frame) return;
    let dragging = false;
    let quotable = false;
    let item: string | undefined;
    let request = 0;
    const place = () => {
      request = 0;
      const at = quotable ? selectionSpot(viewport, frame) : undefined;
      const next = at && { ...at, item };
      setSpot((current) =>
        current?.left === next?.left && current?.top === next?.top && current?.item === next?.item
          ? current
          : next,
      );
    };
    const schedule = () => {
      if (!request) request = requestAnimationFrame(place);
    };
    // Reading the selected text costs as much as the selection is long, so
    // it is read once per finished selection, not on every scrolled frame.
    const refresh = () => {
      quotable = !dragging && selectedText(viewport) !== undefined;
      item = quotable ? selectedItem(viewport) : undefined;
      schedule();
    };
    const press = (event: PointerEvent) => {
      // Only primary-button non-Control presses hide the floating quote button;
      // right-clicks and macOS Control-clicks open a context menu whose native
      // tracking may swallow `pointerup`.
      if (typeof event.button === 'number' && event.button !== 0) return;
      if (event.ctrlKey) return;
      const target = event.target as Node;
      if (button.current?.contains(target) || rememberButton.current?.contains(target)) return;
      dragging = true;
      refresh();
    };
    const release = () => {
      if (!dragging) return;
      dragging = false;
      refresh();
    };
    // A pane opening, the window resizing, or content reflowing moves the
    // selected text without a scroll.
    const layout = new ResizeObserver(schedule);
    layout.observe(viewport);
    for (const content of viewport.children) layout.observe(content);
    document.addEventListener('selectionchange', refresh);
    document.addEventListener('pointerdown', press, true);
    window.addEventListener('pointerup', release, true);
    window.addEventListener('pointercancel', release, true);
    window.addEventListener('contextmenu', release, true);
    viewport.addEventListener('scroll', schedule, { passive: true });
    return () => {
      cancelAnimationFrame(request);
      layout.disconnect();
      document.removeEventListener('selectionchange', refresh);
      document.removeEventListener('pointerdown', press, true);
      window.removeEventListener('pointerup', release, true);
      window.removeEventListener('pointercancel', release, true);
      window.removeEventListener('contextmenu', release, true);
      viewport.removeEventListener('scroll', schedule);
    };
  }, [scroller]);
  const take = (text: string) => {
    setSpot(undefined);
    document.getSelection()?.removeAllRanges();
    quote(text);
  };
  // Each transcript or document answers only for a selection inside it, so
  // in a split view the quote lands in the composer beside the selected
  // text; with nothing selected there the chord passes through untouched.
  // Kept in a layout-updated ref rather than `useEffectEvent` because
  // React 19.2 skips flushing `useEffectEvent` updates on `SimpleMemoComponent`.
  const shortcutRef = useRef<(event: KeyboardEvent) => void>(() => {});
  useLayoutEffect(() => {
    shortcutRef.current = (event: KeyboardEvent) => {
      if (disabled || event.defaultPrevented) return;
      if (resolve(keys, event)?.action !== 'quote_selection') return;
      const text = scroller.current && selectedText(scroller.current);
      if (!text) return;
      event.preventDefault();
      trackCommand('quote_selection', ranVia(event));
      take(text);
    };
  });
  useEffect(() => {
    const key = (event: KeyboardEvent) => shortcutRef.current(event);
    window.addEventListener('keydown', key);
    return () => window.removeEventListener('keydown', key);
  }, []);
  const quoteTitle = `Quote in message ${label(keys, 'quote_selection')}`.trim();
  return (
    <div className="quote-selection" ref={layer}>
      {spot?.item && remember && (
        <button
          ref={rememberButton}
          type="button"
          className="quote-selection-button remember"
          aria-label="Remember this"
          title="Remember this"
          style={{ left: spot.left + SIZE + GAP, top: spot.top }}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => {
            rememberSelectionClicked(() => {
              const viewport = scroller.current;
              const text = viewport && selectedText(viewport);
              const item = selectedItem(viewport);
              setSpot(undefined);
              if (!text || !item) return;
              document.getSelection()?.removeAllRanges();
              remember(text, item);
            });
          }}
        >
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
            <path
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              d="M4 2.5h8a1 1 0 0 1 1 1v10l-5-3-5 3v-10a1 1 0 0 1 1-1z"
            />
          </svg>
        </button>
      )}
      {spot && !disabled && (
        <button
          ref={button}
          type="button"
          className="quote-selection-button"
          aria-label="Quote in message"
          title={quoteTitle}
          style={{ left: spot.left, top: spot.top }}
          // Keep the selection: pressing a button would otherwise clear it.
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => {
            quoteSelectionClicked(() => {
              const text = scroller.current && selectedText(scroller.current);
              if (text) take(text);
              else setSpot(undefined);
            });
          }}
        >
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
            <path
              fill="currentColor"
              d="M1.95 10.2C1.95 7.1 3.6 4.55 6.55 3.3l.55 1.05C5.4 5.25 4.55 6.45 4.3 7.75A2.45 2.45 0 1 1 1.95 10.2ZM8.95 10.2c0-3.1 1.65-5.65 4.6-6.9l.55 1.05c-1.7.9-2.55 2.1-2.8 3.4a2.45 2.45 0 1 1-2.35 2.45Z"
            />
          </svg>
        </button>
      )}
    </div>
  );
});

/**
 * The id of the one message the selection lies within, when it is one
 * that can be remembered from (`rememberable`, marked on the article). A
 * memory has one author, taken from its source message, so a selection
 * reaching into a second message has none to remember from.
 */
export function selectedItem(viewport: HTMLElement | null): string | undefined {
  const selection = document.getSelection();
  if (!viewport || !selection || selection.isCollapsed || !selection.rangeCount) return;
  const range = selection.getRangeAt(0);
  const start = messageOf(range.startContainer);
  const end = messageOf(range.endContainer);
  if (!start || start !== end || !viewport.contains(start)) return;
  if (!start.hasAttribute('data-rememberable')) return;
  return start.getAttribute('data-item-id') ?? undefined;
}

function messageOf(node: Node): Element | null {
  const element = node instanceof Text ? node.parentElement : (node as Element | null);
  return element?.closest('[data-item-id]') ?? null;
}

/** The selected text, when the selection lies within `viewport` and is not blank. */
function selectedText(viewport: HTMLElement): string | undefined {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return;
  if (!viewport.contains(selection.getRangeAt(0).commonAncestorContainer)) return;
  return selectionText(selection);
}

/**
 * The text `selection` holds as the page shows it, with a line break
 * between blocks, never its markup; none when it is empty or blank.
 */
function selectionText(selection: Selection): string | undefined {
  if (selection.isCollapsed || !selection.rangeCount) return;
  const text = selection.toString();
  return text.trim() ? text : undefined;
}

/**
 * Where the quote button goes, relative to `frame`: above the start of the
 * selection, or below its first line when the view has no room above it.
 * While the start is scrolled above the view and the rest of the selection
 * is still in it, the button stays at the top of the view. None once the
 * whole selection scrolls away.
 */
function selectionSpot(viewport: HTMLElement, frame: HTMLElement) {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return;
  const range = selection.getRangeAt(0);
  const view = viewport.getBoundingClientRect();
  const whole = range.getBoundingClientRect();
  if (whole.bottom < view.top || whole.top > view.bottom) return;
  const start = startBox(range) ?? whole;
  const above = start.top - GAP - SIZE;
  const top =
    above >= view.top + EDGE ? above : start.top >= view.top ? start.bottom + GAP : view.top;
  const box = frame.getBoundingClientRect();
  return {
    left: Math.round(
      clamp(start.left - SIZE / 2, view.left + EDGE, view.right - SIZE - EDGE) - box.left,
    ),
    top: Math.round(clamp(top, view.top + EDGE, view.bottom - SIZE - EDGE) - box.top),
  };
}

/** The box of the first selected character, else of the first laid-out part of `range`. */
function startBox(range: Range): DOMRect | undefined {
  const shown = (box: DOMRect) => box.width > 0 && box.height > 0;
  const { startContainer: node, startOffset: offset } = range;
  if (node instanceof Text && offset < node.length) {
    const glyph = document.createRange();
    glyph.setStart(node, offset);
    glyph.setEnd(node, offset + 1);
    const box = glyph.getBoundingClientRect();
    if (shown(box)) return box;
  }
  // A start between elements, or on whitespace that takes no space.
  return [...range.getClientRects()].find(shown);
}

function clamp(value: number, min: number, max: number) {
  return Math.max(min, Math.min(value, max));
}
