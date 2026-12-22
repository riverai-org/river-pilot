import {
  useCallback,
  useContext,
  useImperativeHandle,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type Ref,
  type RefObject,
} from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ActionMenu, atPointer, type MenuAction, type MenuPlace } from './ActionMenu';
import { copyShownRichText, copyShownText } from './contentActions';
import {
  captureDomRanges,
  isEditableTarget,
  restoreRanges,
  sameRanges,
  takePreContextSnapshot,
} from './contextMenuGuard';
import {
  chordLabel,
  isMac,
  KeyConfig,
  label as keyLabel,
  matches as matchesChord,
  parseChord,
  resolve as resolveKey,
} from './keys';
import { trackCommand } from './usage';
import { quoteSelectionClicked, rememberSelectionClicked, selectedItem } from './QuoteSelection';
import { report } from './report';
import { elementClipboard, selectionClipboard, type RichClipboardData } from './richCopy';

const SKIP_CONTEXT_CHROME = [
  'button:not(.message-reference)',
  '[role="button"]',
  '[role="menu"]',
  'summary',
  'input',
  'select',
  '.message-meta',
  '.peer-reply-header',
  '.markdown-table-tools',
  '.copy-code',
  '.expand-diagram',
  '.copy-diagram',
  '.save-diagram',
  '.image-actions',
  '.show-more',
  '.diff-more',
  '.dismiss-alert',
  '.cm-gutters',
  '.cm-panels',
  '.cm-tooltip',
].join(', ');

const SELECTION_INLINE_OR_BLOCK =
  'p, li, td, th, pre, code, blockquote, h1, h2, h3, h4, h5, h6, .changes-line, .diff-line';

const SECONDARY_COPY_SURFACE = [
  '.markdown',
  '.daily-body',
  '.daily-file-preview pre',
  '.daily-file-preview',
  '.need-brief',
  '.need-body',
  '.need-headline',
  '.need-why',
  '.need-recommendation',
  '.dock-context',
  '.report-card-body',
  '.instruction-preview',
  '.third-party-notices pre',
  '.third-party-notices p',
  '.update-notes',
  'dialog pre',
  'dialog p',
  '[role="dialog"] pre',
  '[role="dialog"] p',
  '.modal p',
  '.approval-text',
  '.approval-description',
  '.approval-command p',
  '.approval-reason',
  '.approval-fields',
  '.plan-overview',
  '.document-error',
  '.plan-load-error',
  '.plan-load-warning',
  '.plan-warning',
  '.error-details',
].join(', ');

const SELECTION_HIT_SLOP_X = 4;
const SELECTION_HIT_SLOP_Y = 4;
const COPY_CHORD = parseChord('mod+c');
const LOOK_UP_LABEL_MAX_CHARS = 24;

/** Formats the macOS `Look Up “…”` menu label with clean Unicode truncation. */
export function lookUpLabel(selected: string): string | undefined {
  const normalized = selected.replace(/\s+/g, ' ').trim();
  if (!normalized) return undefined;
  const chars = Array.from(normalized);
  const snippet =
    chars.length <= LOOK_UP_LABEL_MAX_CHARS
      ? normalized
      : `${chars.slice(0, LOOK_UP_LABEL_MAX_CHARS).join('').trimEnd()}…`;
  return `Look Up “${snippet}”`;
}

function rangeIntersectsNode(range: Range, node: Node): boolean {
  try {
    return range.intersectsNode(node);
  } catch {
    return false;
  }
}

function selectionCandidateRects(doc: Document, range: Range): DOMRect[] {
  const rects: DOMRect[] = [];
  const root = range.commonAncestorContainer;
  if (root.nodeType === Node.ELEMENT_NODE) {
    const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    let node = walker.nextNode() as Text | null;
    while (node) {
      if (node.data.length > 0 && rangeIntersectsNode(range, node)) {
        const sub = doc.createRange();
        const start = node === range.startContainer ? range.startOffset : 0;
        const end = node === range.endContainer ? range.endOffset : node.data.length;
        if (end > start) {
          sub.setStart(node, start);
          sub.setEnd(node, end);
          for (const rect of sub.getClientRects?.() ?? []) {
            if (rect.width > 0 && rect.height > 0) rects.push(rect);
          }
        }
      }
      node = walker.nextNode() as Text | null;
    }
  }
  if (rects.length > 0) return rects;
  for (const rect of range.getClientRects?.() ?? []) {
    if (rect.width > 0 && rect.height > 0) rects.push(rect);
  }
  return rects;
}

function smallerRect(a: DOMRect, b: DOMRect): boolean {
  if (Math.abs(a.height - b.height) > 0.5) return a.height < b.height;
  return a.width < b.width;
}

function selectionLookUpPoint(
  doc: Document,
  fallbackX: number,
  fallbackY: number,
): { x: number; y: number } {
  const selection = doc.getSelection();
  if (selection && !selection.isCollapsed && selection.rangeCount > 0) {
    const range = selection.getRangeAt(0);
    const rects = selectionCandidateRects(doc, range);
    let bestHit: DOMRect | undefined;
    let bestAny: DOMRect | undefined;
    for (const rect of rects) {
      if (!bestAny || smallerRect(rect, bestAny)) bestAny = rect;
      if (pointInRect(fallbackX, fallbackY, rect)) {
        if (!bestHit || smallerRect(rect, bestHit)) bestHit = rect;
      }
    }
    const chosen = bestHit ?? bestAny;
    if (chosen) return { x: chosen.left, y: chosen.bottom };
    const bounds = range.getBoundingClientRect?.();
    if (bounds && (bounds.width > 0 || bounds.height > 0)) {
      return { x: bounds.left, y: bounds.bottom };
    }
  }
  return { x: fallbackX, y: fallbackY };
}

export interface MessageCopyEntry {
  text: string;
  html?(): string | undefined;
  fail(error: unknown): void;
}

export interface DocumentCopyAction {
  label: string;
  copy(anchor: HTMLElement): void;
}

const messageCopies = new WeakMap<Element, MessageCopyEntry>();
const codeBlockCopies = new WeakMap<Element, () => string>();
const diffCopies = new WeakMap<Element, () => string>();

/** Registers `article` as a copyable chat message while its `MessageMeta` is mounted and uncut. */
export function registerMessageCopy(article: Element, entry: MessageCopyEntry): () => void {
  messageCopies.set(article, entry);
  return () => {
    if (messageCopies.get(article) === entry) messageCopies.delete(article);
  };
}

/** Registers a `.markdown-code-block` element as copyable while uncut. */
export function registerCodeBlockCopy(block: Element, getText: () => string): () => void {
  codeBlockCopies.set(block, getText);
  return () => {
    if (codeBlockCopies.get(block) === getText) codeBlockCopies.delete(block);
  };
}

/** Registers a `.changes-diff` or `.inline-diff` element as copyable. */
export function registerDiffCopy(diff: Element, getText: () => string): () => void {
  diffCopies.set(diff, getText);
  return () => {
    if (diffCopies.get(diff) === getText) diffCopies.delete(diff);
  };
}

function targetElement(target: EventTarget | null): Element | null {
  if (target instanceof Element) return target;
  if (target instanceof Node) return target.parentElement;
  return null;
}

function pointInRect(
  x: number,
  y: number,
  rect: DOMRect,
  slopX = SELECTION_HIT_SLOP_X,
  slopY = SELECTION_HIT_SLOP_Y,
): boolean {
  return (
    rect.width > 0 &&
    rect.height > 0 &&
    x >= rect.left - slopX &&
    x <= rect.right + slopX &&
    y >= rect.top - slopY &&
    y <= rect.bottom + slopY
  );
}

function clearSelectionInside(doc: Document, viewport: HTMLElement) {
  const selection = doc.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return;
  const container = targetElement(selection.getRangeAt(0).commonAncestorContainer);
  if (container && viewport.contains(container)) {
    selection.removeAllRanges();
  }
}

function rangeHitsTarget(
  range: Range,
  rects: DOMRect[],
  viewport: HTMLElement,
  targetNode: Node,
  targetEl: Element,
  event: Pick<MouseEvent, 'clientX' | 'clientY'>,
  hasPointerCoords: boolean,
  strictPointer = false,
): boolean {
  if (range.collapsed) return false;
  const selectionContainer = targetElement(range.commonAncestorContainer);
  if (!selectionContainer || !viewport.contains(selectionContainer)) return false;

  // Keyboard context menu (Shift+F10 / ContextMenu key at (0, 0)):
  // any active selection inside this surface qualifies.
  if (!hasPointerCoords) return true;

  // When layout rects are available (real browsers), pointer hit-testing cleanly
  // distinguishes right-clicking highlighted text from unselected text nearby.
  if (rects.length > 0) {
    const slopX = strictPointer ? 0 : SELECTION_HIT_SLOP_X;
    const slopY = strictPointer ? 0 : SELECTION_HIT_SLOP_Y;
    return rects.some((rect) => pointInRect(event.clientX, event.clientY, rect, slopX, slopY));
  }

  // Without layout rects (headless jsdom), verify the clicked node intersects
  // the selection and is not merely an outer scroll/layout container wrapping it.
  if (
    targetEl !== selectionContainer &&
    targetEl.contains(selectionContainer) &&
    (targetEl === viewport || !targetEl.closest(SELECTION_INLINE_OR_BLOCK))
  ) {
    return false;
  }
  try {
    return range.intersectsNode(targetNode);
  } catch {
    return false;
  }
}

function resolveSelectionForContextMenu(
  event: MouseEvent,
  viewport: HTMLElement,
  targetNode: Node,
  targetEl: Element,
): boolean {
  const doc = viewport.ownerDocument;
  const hasPointerCoords = event.clientX !== 0 || event.clientY !== 0;
  const snapshot = takePreContextSnapshot(event, event);

  // If a selection already existed before the contextual press and the pointer
  // landed inside it, preserve that full selection (restoring it if WebKit
  // collapsed or shrank it to a single word before `contextmenu` fired).
  if (snapshot?.hadSelection) {
    const hitSnapshot = snapshot.ranges.some((entry) =>
      rangeHitsTarget(
        entry.range,
        entry.rects,
        viewport,
        targetNode,
        targetEl,
        event,
        hasPointerCoords,
      ),
    );
    if (hitSnapshot) {
      const liveSelection = doc.getSelection();
      if (!liveSelection || !sameRanges(liveSelection, snapshot.ranges)) {
        restoreRanges(doc, snapshot.ranges);
      }
      return true;
    }
  }

  // Either no selection existed before the contextual press, or the pointer
  // landed outside the prior selection. Accept a live selection that hits the
  // pointer so standard macOS contextual word selection stays highlighted and
  // populates the selection section of the menu. For a fresh contextual press,
  // require a strict (0px slop) hit on non-whitespace text so right-clicking
  // whitespace or padding right beside text still opens the block-only menu.
  const liveRanges = captureDomRanges(doc);
  const freshContextual = snapshot !== null;
  const hitLive = liveRanges.some((entry) => {
    if (freshContextual && entry.range.toString().trim().length === 0) return false;
    return rangeHitsTarget(
      entry.range,
      entry.rects,
      viewport,
      targetNode,
      targetEl,
      event,
      hasPointerCoords,
      freshContextual,
    );
  });
  if (hitLive) return true;

  // If WebKit created a fresh contextual selection that does not strictly hit
  // non-whitespace text at the pointer (e.g. snapping to the last word on a line
  // or selecting whitespace when right-clicking padding), drop that stray highlight
  // so block-only clicks stay clean.
  if (snapshot && liveRanges.length > 0) {
    const liveSelection = doc.getSelection();
    if (!snapshot.hadSelection || (liveSelection && !sameRanges(liveSelection, snapshot.ranges))) {
      clearSelectionInside(doc, viewport);
    }
  }
  return false;
}

/** Shared button handlers. */

export function copySelectionClicked(
  data: RichClipboardData,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
) {
  copyShownRichText(data.plain, data.html, anchor, fail);
}

export function copyCodeClicked(copy: () => void) {
  copy();
}

export function copyMessageClicked(
  text: string,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
  html?: string,
) {
  copyShownRichText(text, html, anchor, fail);
}

export function copyToolOutputClicked(
  text: string,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
) {
  copyShownText(text, anchor, fail);
}

export function copyDiffClicked(
  text: string,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
) {
  copyShownText(text, anchor, fail);
}

export interface ContentContextMenuHandle {
  handleContextMenu(event: ReactMouseEvent<HTMLElement>): void;
}

function approvalCommandText(pre: Element): string {
  const clone = pre.cloneNode(true) as Element;
  for (const prompt of clone.querySelectorAll('.approval-prompt')) prompt.remove();
  return (clone.textContent ?? '').trim();
}

function resolveTargetActions(
  viewport: HTMLElement,
  target: Element,
  anchor: HTMLElement,
  fail: (error: unknown) => void,
  documentCopy?: DocumentCopyAction,
  extraActions?: () => MenuAction[],
): MenuAction[] {
  const actions: MenuAction[] = [];

  const codeBlock = target.closest('.markdown-code-block');
  if (codeBlock && viewport.contains(codeBlock)) {
    const code = codeBlockCopies.get(codeBlock)?.();
    if (code) {
      actions.push({
        label: 'Copy code',
        run: () => {
          const latest = codeBlockCopies.get(codeBlock)?.() ?? code;
          if (latest) copyCodeClicked(() => copyShownText(latest, anchor, fail));
        },
      });
    }
  } else {
    const toolPre = target.closest('.run-command, .run-output:not(.preview), .trace-field > pre');
    if (toolPre && viewport.contains(toolPre)) {
      const output = toolPre.textContent ?? '';
      if (output.trim()) {
        actions.push({
          label: toolPre.classList.contains('run-command') ? 'Copy command' : 'Copy output',
          run: () => {
            const latest = toolPre.textContent ?? output;
            if (latest.trim()) copyToolOutputClicked(latest, anchor, fail);
          },
        });
      }
    } else {
      const approvalPre = target.closest('.approval-command pre');
      if (approvalPre && viewport.contains(approvalPre)) {
        const command = approvalCommandText(approvalPre);
        if (command) {
          actions.push({
            label: 'Copy command',
            run: () => {
              const latest = approvalCommandText(approvalPre) || command;
              copyToolOutputClicked(latest, anchor, fail);
            },
          });
        }
      } else {
        const diffBlock = target.closest('.changes-diff, .inline-diff');
        if (diffBlock && viewport.contains(diffBlock)) {
          const diffText = diffCopies.get(diffBlock)?.();
          if (diffText?.trim()) {
            actions.push({
              label: 'Copy diff',
              run: () => {
                const latest = diffCopies.get(diffBlock)?.() ?? diffText;
                if (latest.trim()) copyDiffClicked(latest, anchor, fail);
              },
            });
          }
        }
      }
    }
  }

  const article = target.closest('article.message');
  if (article && viewport.contains(article)) {
    const message = messageCopies.get(article);
    if (message && message.text.trim()) {
      actions.push({
        label: 'Copy message',
        run: () => {
          const current = messageCopies.get(article) ?? message;
          copyMessageClicked(current.text, anchor, current.fail, current.html?.());
        },
      });
    }
  }

  if (documentCopy) {
    actions.push({
      label: documentCopy.label,
      run: () => documentCopy.copy(anchor),
    });
  }

  if (extraActions) {
    actions.push(...extraActions());
  }

  if (actions.length === 0 && !article) {
    const secondarySurface = target.closest(SECONDARY_COPY_SURFACE);
    if (secondarySurface && viewport.contains(secondarySurface)) {
      const initial = elementClipboard(secondarySurface);
      if (initial) {
        actions.push({
          label: 'Copy text',
          run: () => {
            const latest = elementClipboard(secondarySurface) ?? initial;
            copySelectionClicked(latest, anchor, fail);
          },
        });
      }
    }
  }

  return actions;
}

function menuPlace(
  event: ReactMouseEvent<HTMLElement>,
  target: Element,
  onSelection: boolean,
): MenuPlace {
  if (event.clientX !== 0 || event.clientY !== 0) return atPointer(event, target);
  const selection = onSelection ? target.ownerDocument.getSelection() : null;
  const rect =
    selection && selection.rangeCount > 0 && !selection.isCollapsed
      ? selection.getRangeAt(0).getBoundingClientRect()
      : target.getBoundingClientRect();
  if (rect.width > 0 || rect.height > 0) {
    return { x: Math.round(rect.left), y: Math.round(rect.bottom + 4), from: target };
  }
  return atPointer(event, target);
}

/**
 * River Pilot's custom right-click menu for reading surfaces (chat transcript,
 * plans, briefs, unified Document Reader, Markdown file previews, diff viewers,
 * expanded table lightboxes, and fallback reading panels) on both plain text
 * and selected text.
 *
 * State lives strictly inside this component so opening or dismissing the
 * menu never re-renders the surrounding transcript or document pane. Parents
 * forward React's bubbling `onContextMenu` to `ref.current?.handleContextMenu`,
 * so child menus (links, images, Mermaid diagrams, attachments) run first and
 * claim the event via `preventDefault()` before this menu ever opens.
 */
export function ContentContextMenu({
  ref,
  scroller,
  quote,
  quoteDisabled = false,
  remember,
  documentCopy,
  extraActions,
  fail = report,
  label = 'Text actions',
}: {
  ref?: Ref<ContentContextMenuHandle>;
  /** DOM boundary scoping selection and block discovery; omit for document-wide fallback (including portals). */
  scroller?: RefObject<HTMLElement | null>;
  quote?(text: string): void;
  quoteDisabled?: boolean;
  remember?(text: string, itemId: string): void;
  documentCopy?: DocumentCopyAction;
  extraActions?(): MenuAction[];
  fail?(error: unknown): void;
  label?: string;
}) {
  const keys = useContext(KeyConfig);
  const [open, setOpen] = useState<{ seq: number; at: MenuPlace; actions: MenuAction[] }>();
  const sequence = useRef(0);
  const close = useCallback(() => setOpen(undefined), []);

  useImperativeHandle(
    ref,
    () => ({
      handleContextMenu(event: ReactMouseEvent<HTMLElement>) {
        // Yield to any child context menu (links, images, Mermaid diagrams, attachments).
        if (event.defaultPrevented || event.isDefaultPrevented()) return;
        // Keep the native OS editing menu on editable controls inside the surface.
        if (isEditableTarget(event.target)) return;
        const targetNode = event.target instanceof Node ? event.target : null;
        const target = targetElement(targetNode);
        const viewport = scroller ? scroller.current : (target?.ownerDocument.body ?? null);
        if (!viewport || !targetNode || !target) return;
        if (target.closest(SKIP_CONTEXT_CHROME)) {
          setOpen(undefined);
          return;
        }

        const anchor = target instanceof HTMLElement ? target : (target.parentElement ?? viewport);
        const onSelection = resolveSelectionForContextMenu(
          event.nativeEvent,
          viewport,
          targetNode,
          target,
        );
        const clipboard = onSelection ? selectionClipboard(viewport) : undefined;
        const selected = clipboard?.plain;
        const selectionActions: MenuAction[] = [];

        if (clipboard && selected !== undefined && selected.length > 0) {
          if (isMac() && selected.trim().length > 0) {
            const labelText = lookUpLabel(selected);
            if (labelText) {
              const point = selectionLookUpPoint(
                target.ownerDocument,
                event.clientX,
                event.clientY,
              );
              selectionActions.push({
                label: labelText,
                run: () => {
                  void invoke('look_up_text', {
                    text: selected,
                    x: point.x,
                    y: point.y,
                    viewportWidth: window.innerWidth,
                    viewportHeight: window.innerHeight,
                  }).catch(fail);
                },
              });
            }
          }
          selectionActions.push({
            label: 'Copy',
            shortcut: chordLabel('mod+c') || undefined,
            matchesShortcut: (keyEvent) => matchesChord(COPY_CHORD, keyEvent) !== null,
            run: () => copySelectionClicked(clipboard, anchor, fail),
          });
          if (selected.trim().length > 0) {
            if (quote && !quoteDisabled) {
              selectionActions.push({
                label: 'Quote in message',
                shortcut: keyLabel(keys, 'quote_selection') || undefined,
                matchesShortcut: (keyEvent) =>
                  resolveKey(keys, keyEvent)?.action === 'quote_selection',
                run: () =>
                  quoteSelectionClicked(() => {
                    trackCommand('quote_selection', 'menu');
                    document.getSelection()?.removeAllRanges();
                    quote(selected);
                  }),
              });
            }
            if (remember) {
              const itemId = selectedItem(viewport);
              if (itemId) {
                selectionActions.push({
                  label: 'Remember this',
                  run: () =>
                    rememberSelectionClicked(() => {
                      document.getSelection()?.removeAllRanges();
                      remember(selected, itemId);
                    }),
                });
              }
            }
          }
        }

        const contextActions = resolveTargetActions(
          viewport,
          target,
          anchor,
          fail,
          documentCopy,
          extraActions,
        );
        if (selectionActions.length > 0 && contextActions.length > 0) {
          contextActions[0] = { ...contextActions[0], separator: true };
        }
        const actions = [...selectionActions, ...contextActions];
        if (actions.length === 0) {
          setOpen(undefined);
          return;
        }

        event.preventDefault();
        sequence.current += 1;
        setOpen({
          seq: sequence.current,
          at: menuPlace(event, target, onSelection),
          actions,
        });
      },
    }),
    [scroller, quote, quoteDisabled, remember, documentCopy, extraActions, fail, keys],
  );

  if (!open) return null;
  return (
    <ActionMenu
      key={open.seq}
      at={open.at}
      label={label}
      className="content-context-menu"
      actions={open.actions}
      close={close}
      preserveSelection
    />
  );
}
