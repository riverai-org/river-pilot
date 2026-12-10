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

export interface SnapshotRange {
  range: Range;
  rects: DOMRect[];
}

export interface PreContextSnapshot {
  hadSelection: boolean;
  ranges: SnapshotRange[];
  clientX: number;
  clientY: number;
  fromPointerDown: boolean;
  consumedEvent: Event | null;
}

let preContextTrackerInstalled = false;
let preContextSnapshot: PreContextSnapshot | null = null;
let preContextResetTimer: ReturnType<typeof setTimeout> | undefined;

function clearPreContextSnapshot() {
  clearTimeout(preContextResetTimer);
  preContextResetTimer = undefined;
  preContextSnapshot = null;
}

function schedulePreContextReset() {
  clearTimeout(preContextResetTimer);
  preContextResetTimer = setTimeout(clearPreContextSnapshot, 0);
}

export function captureDomRanges(doc: Document): SnapshotRange[] {
  const selection = doc.getSelection();
  if (
    !selection ||
    selection.isCollapsed ||
    selection.rangeCount === 0 ||
    selection.toString().length === 0
  ) {
    return [];
  }
  const ranges: SnapshotRange[] = [];
  for (let i = 0; i < selection.rangeCount; i++) {
    const range = selection.getRangeAt(i);
    if (range.collapsed) continue;
    ranges.push({ range: range.cloneRange(), rects: visibleRects(range) });
  }
  return ranges;
}

export function sameRanges(selection: Selection, expected: readonly SnapshotRange[]): boolean {
  if (selection.isCollapsed || selection.rangeCount !== expected.length) return false;
  for (let i = 0; i < expected.length; i++) {
    const live = selection.getRangeAt(i);
    const saved = expected[i].range;
    if (
      live.startContainer !== saved.startContainer ||
      live.startOffset !== saved.startOffset ||
      live.endContainer !== saved.endContainer ||
      live.endOffset !== saved.endOffset
    ) {
      return false;
    }
  }
  return true;
}

export function restoreRanges(doc: Document, ranges: readonly SnapshotRange[]) {
  const connected = ranges
    .map((entry) => entry.range)
    .filter((range) => range.startContainer.isConnected && range.endContainer.isConnected);
  if (connected.length === 0) return;
  const selection = doc.getSelection();
  if (!selection) return;
  selection.removeAllRanges();
  for (const range of connected) selection.addRange(range.cloneRange());
}

function isContextualPress(event: MouseEvent): boolean {
  if (event.button === 2) return true;
  // macOS Control+primary-click opens the contextual menu and triggers
  // WebKit's `shouldSelectOnContextualMenuClick` before `contextmenu`.
  return event.button === 0 && event.ctrlKey && !event.metaKey && !event.altKey;
}

/**
 * Tracks the pre-existing selection on secondary-button and macOS Control-click
 * presses before WebKit's `shouldSelectOnContextualMenuClick` mutates it:
 * - Lets link handlers tell a pre-existing spanning selection apart from a
 *   fresh macOS contextual word auto-selection on an unselected link.
 * - Lets `ContentContextMenu` preserve an existing multi-word/spanning selection
 *   if right-clicking inside it causes the browser to collapse or shrink it,
 *   while allowing standard macOS contextual word selection on unselected text.
 */
export function ensurePreContextTracker() {
  if (
    preContextTrackerInstalled ||
    typeof document === 'undefined' ||
    typeof window === 'undefined'
  ) {
    return;
  }
  preContextTrackerInstalled = true;

  const onDown = (event: MouseEvent) => {
    if (!isContextualPress(event)) {
      clearPreContextSnapshot();
      return;
    }
    // `mousedown` follows `pointerdown` for the same contextual press; keep the
    // earliest snapshot captured before any native contextual selection mutation.
    if (
      event.type === 'mousedown' &&
      preContextSnapshot?.fromPointerDown &&
      preContextSnapshot.consumedEvent === null
    ) {
      return;
    }
    clearTimeout(preContextResetTimer);
    preContextResetTimer = undefined;
    const targetNode = event.target instanceof Node ? event.target : null;
    const doc = targetNode?.ownerDocument ?? document;
    const ranges = captureDomRanges(doc);
    preContextSnapshot = {
      hadSelection: ranges.length > 0,
      ranges,
      clientX: event.clientX,
      clientY: event.clientY,
      fromPointerDown: event.type === 'pointerdown',
      consumedEvent: null,
    };
  };

  const onUp = (event: MouseEvent) => {
    if (!preContextSnapshot) return;
    if (event.button === 2 || event.button === 0) {
      // Windows dispatches `contextmenu` synchronously right after `mouseup`,
      // so defer cleanup to the next macrotask rather than clearing synchronously.
      schedulePreContextReset();
    }
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (['Control', 'Meta', 'Shift', 'Alt'].includes(event.key)) return;
    clearPreContextSnapshot();
  };

  document.addEventListener('pointerdown', onDown, true);
  document.addEventListener('mousedown', onDown, true);
  window.addEventListener('pointerup', onUp, true);
  window.addEventListener('mouseup', onUp, true);
  window.addEventListener('pointercancel', clearPreContextSnapshot, true);
  window.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('blur', clearPreContextSnapshot);
}

ensurePreContextTracker();

/**
 * Returns the pre-context selection snapshot associated with `nativeEvent`,
 * binding it to `nativeEvent` so both link checks and `ContentContextMenu` on
 * the same bubbling event observe the exact same pre-click selection state.
 */
export function takePreContextSnapshot(
  nativeEvent: Event | undefined,
  coords: Pick<MouseEvent, 'clientX' | 'clientY'>,
): PreContextSnapshot | null {
  ensurePreContextTracker();
  if (!preContextSnapshot) return null;
  const hasPointerCoords = coords.clientX !== 0 || coords.clientY !== 0;
  const pointerMismatch =
    !hasPointerCoords && (preContextSnapshot.clientX !== 0 || preContextSnapshot.clientY !== 0);
  if (
    !pointerMismatch &&
    (preContextSnapshot.consumedEvent === null ||
      (nativeEvent !== undefined && preContextSnapshot.consumedEvent === nativeEvent))
  ) {
    if (nativeEvent) preContextSnapshot.consumedEvent = nativeEvent;
    schedulePreContextReset();
    return preContextSnapshot;
  }
  clearPreContextSnapshot();
  return null;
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
 * `contenteditable="false"` islands (such as CodeMirror widgets) inside an
 * editable ancestor, and includes CodeMirror's `.cm-selectionLayer` /
 * `.cm-selectionBackground` when its sibling `.cm-content` is editable.
 */
export function isEditableTarget(target: EventTarget | null): boolean {
  const element = targetElement(target);
  if (!element) return false;
  const host = element.closest('input, textarea, [contenteditable]');
  if (host) {
    if (host instanceof HTMLTextAreaElement) return true;
    if (host instanceof HTMLInputElement) return !NON_EDITABLE_INPUT_TYPES.has(host.type);
    const value = host.getAttribute('contenteditable');
    return value !== null && value.toLowerCase() !== 'false';
  }
  const cmSelection = element.closest('.cm-selectionLayer, .cm-selectionBackground');
  if (cmSelection) {
    const content = cmSelection.closest('.cm-editor')?.querySelector('.cm-content');
    if (content) return isEditableTarget(content);
  }
  return false;
}

function rangesSpanLink(
  element: Element,
  ranges: readonly Range[],
  event: Pick<MouseEvent, 'clientX' | 'clientY'>,
): boolean {
  const doc = element.ownerDocument;
  const elementRange = doc.createRange();
  try {
    elementRange.selectNodeContents(element);
  } catch {
    return false;
  }

  const elementText = elementRange.toString().trim();

  for (const range of ranges) {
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
 * Whether a `contextmenu` event on a link or reference chip lands on a
 * pre-existing text selection that genuinely spans beyond `element`.
 *
 * Clamping each selection range to `element`'s contents and comparing actual
 * selected text avoids WebKit boundary-normalization false positives (where an
 * intra-link word selection or macOS contextual auto-selection starts at the
 * trailing offset of the preceding text node, or where `selectNode(element)`
 * places endpoints on the parent element without selecting outside text) and
 * rejects zero-character boundary touches at the start or end of `element`.
 *
 * When a contextual mouse press started with no selection, a fresh macOS
 * WebKit contextual word selection on the link never counts as a spanning
 * selection so `LinkContextMenu` always opens. Conversely, when a pre-existing
 * spanning selection existed before the press, spanning is checked against the
 * pre-click snapshot so `ContentContextMenu` still receives it even if WebKit
 * shrank the selection to a single word inside the link.
 *
 * When only part of a link is covered by a spanning selection and layout rects
 * are available, pointer coordinates are hit-tested against the selected subset
 * so right-clicking the unselected remainder of the link still opens
 * `LinkContextMenu`.
 */
export function isContextMenuOnSpanningLinkSelection(
  element: Element,
  event: Pick<MouseEvent, 'clientX' | 'clientY'> & { nativeEvent?: Event },
): boolean {
  const nativeEvent = event.nativeEvent ?? (event instanceof Event ? event : undefined);
  const snapshot = nativeEvent ? takePreContextSnapshot(nativeEvent, event) : null;
  if (snapshot) {
    if (!snapshot.hadSelection) return false;
    return rangesSpanLink(
      element,
      snapshot.ranges.map((entry) => entry.range),
      event,
    );
  }

  const doc = element.ownerDocument;
  const selection = doc.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return false;
  const ranges: Range[] = [];
  for (let i = 0; i < selection.rangeCount; i++) {
    ranges.push(selection.getRangeAt(i));
  }
  return rangesSpanLink(element, ranges, event);
}

/**
 * Suppresses the WebView's default browser context menu (`Reload`, `Back`,
 * `Forward`, `Inspect`) everywhere except editable text controls (`input`,
 * `textarea`, `contenteditable`, and editable CodeMirror editors). Custom
 * menus (`ContentContextMenu`, `LinkContextMenu`, etc.) handle their own
 * events before this guard runs. Returns an unsubscribe callback.
 */
export function installContextMenuGuard(root: EventTarget = document): () => void {
  const listener = (event: Event) => {
    if (event.defaultPrevented) return;
    if (!isEditableTarget(event.target)) {
      event.preventDefault();
    }
  };
  root.addEventListener('contextmenu', listener);
  return () => root.removeEventListener('contextmenu', listener);
}
