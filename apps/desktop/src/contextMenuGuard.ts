/** Input types that are interactive controls rather than text-editing fields. */
const NON_EDITABLE_INPUT_TYPES = new Set([
  'button',
  'checkbox',
  'color',
  'file',
  'hidden',
  'image',
  'radio',
  'range',
  'reset',
  'submit',
]);

/** Interactive controls and chrome islands inside content surfaces that suppress the browser menu. */
const CHROME_IN_CONTENT = [
  'button:not(.message-reference)',
  '[role="button"]',
  'summary',
  'input',
  'select',
  '.message-meta',
  '.peer-reply-header',
  '.markdown-table-tools',
  '.image-actions',
  '.cm-gutters',
  '.cm-panels',
  '.cm-tooltip',
].join(', ');

/**
 * Reading and editing content surfaces where right-click opens the native OS
 * context menu (Copy, Look Up, Translate, Services, spelling) unless a more
 * specific child menu (such as `LinkContextMenu`, image, or Mermaid) handled it.
 */
const CONTENT_SURFACE = [
  '.message',
  '.markdown',
  '.plan-overview',
  '.plan-tasks',
  '.changes-diff',
  '.inline-diff',
  '.cm-content',
  '.cm-selectionLayer',
  '.cm-selectionBackground',
  '.daily-rendered',
  '.daily-body',
  '.daily-results',
  '.daily-file-preview',
  '.approval-command',
  '.approval-fields',
  '.approval-text',
  '.approval-reason',
  '.approval-answered',
  '.decision-brief',
  '.need-headline',
  '.need-why',
  '.need-brief',
  '.need-recommendation',
  '.need-body',
  '.document-error',
  '.plan-load-error',
  '.plan-load-warning',
  '.plan-warning',
  '.error-details',
  '.status-reported-text',
  '.notice-card p',
  '[role="document"]',
  'pre',
].join(', ');

const SELECTION_HIT_SLOP_X = 2;
const SELECTION_HIT_SLOP_Y = 3;

function targetElement(target: EventTarget | null): Element | null {
  if (target instanceof Element) return target;
  if (target instanceof Node) return target.parentElement;
  return null;
}

function pointInRect(x: number, y: number, rect: DOMRect): boolean {
  return (
    rect.width > 0 &&
    rect.height > 0 &&
    x >= rect.left - SELECTION_HIT_SLOP_X &&
    x <= rect.right + SELECTION_HIT_SLOP_X &&
    y >= rect.top - SELECTION_HIT_SLOP_Y &&
    y <= rect.bottom + SELECTION_HIT_SLOP_Y
  );
}

function visibleRects(range: Range): DOMRect[] {
  return [...(range.getClientRects?.() ?? [])].filter((rect) => rect.width > 0 && rect.height > 0);
}

function pointerHitsRange(range: Range, event: Pick<MouseEvent, 'clientX' | 'clientY'>): boolean {
  if (event.clientX === 0 && event.clientY === 0) return true;
  const rects = visibleRects(range);
  if (rects.length === 0) return true;
  return rects.some((rect) => pointInRect(event.clientX, event.clientY, rect));
}

function clampedInsideRange(range: Range, elementRange: Range): Range | null {
  if (range.collapsed) return null;
  try {
    if (
      range.compareBoundaryPoints(Range.END_TO_START, elementRange) >= 0 ||
      range.compareBoundaryPoints(Range.START_TO_END, elementRange) <= 0
    ) {
      return null;
    }
    const insideRange = range.cloneRange();
    if (insideRange.compareBoundaryPoints(Range.START_TO_START, elementRange) < 0) {
      insideRange.setStart(elementRange.startContainer, elementRange.startOffset);
    }
    if (insideRange.compareBoundaryPoints(Range.END_TO_END, elementRange) > 0) {
      insideRange.setEnd(elementRange.endContainer, elementRange.endOffset);
    }
    return insideRange;
  } catch {
    // Detached or cross-document range.
    return null;
  }
}

/**
 * Whether `target` is an editable control that keeps the native OS editing
 * context menu (Cut / Copy / Paste / Spelling). Respects nested
 * `contenteditable="false"` islands (such as CodeMirror Live Preview widgets)
 * inside an editable ancestor.
 */
export function isEditableTarget(target: EventTarget | null): boolean {
  const element = targetElement(target);
  if (!element) return false;
  const host = element.closest('input, textarea, [contenteditable]');
  if (!host) return false;
  if (host instanceof HTMLTextAreaElement) return true;
  if (host instanceof HTMLInputElement) return !NON_EDITABLE_INPUT_TYPES.has(host.type);
  const value = host.getAttribute('contenteditable');
  return value !== null && value.toLowerCase() !== 'false';
}

/**
 * Whether `target` sits inside a reading or editing content surface rather than
 * app chrome. Interactive chrome controls inside content (buttons, disclosure
 * summaries, hover toolbars, CodeMirror gutters/panels/tooltips) return `false`
 * so the guard still suppresses the WebView's default Reload / Inspect menu.
 */
export function isContentTarget(target: EventTarget | null): boolean {
  const element = targetElement(target);
  if (!element) return false;
  if (element.closest(CHROME_IN_CONTENT)) return false;
  return element.closest(CONTENT_SURFACE) !== null;
}

/**
 * Whether a `contextmenu` event on a link or reference chip lands on an active
 * text selection that genuinely spans beyond `element`.
 *
 * Clamping each selection range to `element`'s contents and comparing actual
 * selected text avoids WebKit boundary-normalization false positives (where an
 * intra-link word selection or macOS contextual auto-selection starts at the
 * trailing offset of the preceding text node, or where `selectNode(element)`
 * places endpoints on the parent element without selecting outside text) and
 * rejects zero-character boundary touches at the start or end of `element`.
 *
 * When only part of a link is covered by a spanning selection and layout rects
 * are available, pointer coordinates are hit-tested against the selected subset
 * so right-clicking the unselected remainder of the link still opens
 * `LinkContextMenu`.
 */
export function isContextMenuOnSpanningLinkSelection(
  element: Element,
  event: Pick<MouseEvent, 'clientX' | 'clientY'>,
): boolean {
  const doc = element.ownerDocument;
  const selection = doc.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return false;

  const elementRange = doc.createRange();
  try {
    elementRange.selectNodeContents(element);
  } catch {
    return false;
  }

  const elementText = elementRange.toString().trim();

  for (let i = 0; i < selection.rangeCount; i++) {
    const range = selection.getRangeAt(i);
    const insideRange = clampedInsideRange(range, elementRange);
    if (!insideRange) continue;

    const insideText = insideRange.toString().trim();
    if (!insideText) continue;

    const totalText = range.toString().trim();
    if (totalText.length <= insideText.length) continue;

    if (insideText.length < elementText.length && !pointerHitsRange(insideRange, event)) {
      continue;
    }

    return true;
  }
  return false;
}

/**
 * Fallback for selectable text outside `CONTENT_SURFACE`: when a user has a
 * visible non-collapsed selection covering the right-clicked target (and not an
 * interactive chrome control), keep the native OS context menu available so
 * Copy / Look Up / Translate remain reachable everywhere text can be selected.
 */
function isContextMenuOnTargetSelection(event: Event): boolean {
  const element = targetElement(event.target);
  if (!element || element.closest(CHROME_IN_CONTENT)) return false;

  const doc = element.ownerDocument;
  const selection = doc.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return false;

  const elementRange = doc.createRange();
  try {
    elementRange.selectNodeContents(element);
  } catch {
    return false;
  }

  const coords =
    'clientX' in event && 'clientY' in event
      ? { clientX: Number(event.clientX), clientY: Number(event.clientY) }
      : { clientX: 0, clientY: 0 };

  for (let i = 0; i < selection.rangeCount; i++) {
    const range = selection.getRangeAt(i);
    const insideRange = clampedInsideRange(range, elementRange);
    if (!insideRange || !insideRange.toString().trim()) continue;

    const selectionContainer = targetElement(range.commonAncestorContainer);
    if (
      selectionContainer &&
      element !== selectionContainer &&
      element.contains(selectionContainer)
    ) {
      // Target is an outer container wrapping the selection (such as empty
      // scroll space in `.cm-scroller` or `.messages`), not the selected node.
      const rects = visibleRects(insideRange);
      if (
        rects.length === 0 ||
        (coords.clientX === 0 && coords.clientY === 0) ||
        !rects.some((rect) => pointInRect(coords.clientX, coords.clientY, rect))
      ) {
        continue;
      }
      return true;
    }

    if (pointerHitsRange(insideRange, coords)) return true;
  }
  return false;
}

/**
 * Suppresses the WebView's default browser context menu (`Reload`, `Back`,
 * `Forward`, `Inspect`) on app chrome while allowing the native OS context menu
 * on editable controls, non-editable reading/editing content surfaces, and any
 * active text selection outside chrome controls. Returns an unsubscribe callback.
 */
export function installContextMenuGuard(root: EventTarget = document): () => void {
  const listener = (event: Event) => {
    if (event.defaultPrevented) return;
    if (
      isEditableTarget(event.target) ||
      isContentTarget(event.target) ||
      isContextMenuOnTargetSelection(event)
    ) {
      return;
    }
    event.preventDefault();
  };
  root.addEventListener('contextmenu', listener);
  return () => root.removeEventListener('contextmenu', listener);
}
