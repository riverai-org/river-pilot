import {
  useCallback,
  useImperativeHandle,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type Ref,
  type RefObject,
} from 'react';
import { ActionMenu, atPointer, type MenuAction, type MenuPlace } from './ActionMenu';
import { copyShownRichText, copyShownText } from './contentActions';
import { report } from './report';

const SKIP_CONTEXT_CHROME =
  '.message-meta, .markdown-table-tools, .copy-code, .expand-diagram, .copy-diagram, .save-diagram, .image-actions, .show-more, .dismiss-alert';
const SELECTION_CHROME_EXCLUDE =
  'button:not(.message-reference), [role="button"], .message-meta, .cm-gutters, .cm-panels, .cm-tooltip';
const SELECTION_HIT_SLOP_X = 2;
const SELECTION_HIT_SLOP_Y = 3;

export interface MessageCopyEntry {
  text: string;
  html?(): string | undefined;
  fail(error: unknown): void;
}

const messageCopies = new WeakMap<Element, MessageCopyEntry>();
const codeBlockCopies = new WeakMap<Element, () => string>();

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

function targetElement(target: EventTarget | null): Element | null {
  if (target instanceof Element) return target;
  if (target instanceof Node) return target.parentElement;
  return null;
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
  if (host instanceof HTMLInputElement || host instanceof HTMLTextAreaElement) return true;
  const value = host.getAttribute('contenteditable');
  return value !== null && value.toLowerCase() !== 'false';
}

function pointInRect(x: number, y: number, rect: DOMRect, slopX: number, slopY: number): boolean {
  return (
    rect.width > 0 &&
    rect.height > 0 &&
    x >= rect.left - slopX &&
    x <= rect.right + slopX &&
    y >= rect.top - slopY &&
    y <= rect.bottom + slopY
  );
}

function rangeRects(range: Range): DOMRect[] {
  const rects: DOMRect[] = [];
  for (const rect of range.getClientRects?.() ?? []) {
    if (rect.width > 0 && rect.height > 0) rects.push(rect);
  }
  return rects;
}

function codeMirrorEditorForNode(node: Node | null): Element | null {
  return targetElement(node)?.closest('.cm-editor') ?? null;
}

function codeMirrorSelectionRects(editor: Element): DOMRect[] {
  const rects: DOMRect[] = [];
  for (const bg of editor.querySelectorAll('.cm-selectionBackground')) {
    const rect = bg.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) rects.push(rect);
  }
  return rects;
}

interface SnapshotRange {
  range: Range;
  rects: DOMRect[];
  editor: Element | null;
}

interface SelectionSnapshot {
  ranges: SnapshotRange[];
  cmEditors: Map<Element, DOMRect[]>;
}

interface PreContextSnapshot extends SelectionSnapshot {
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

function captureSelectionSnapshot(doc: Document, targetEl: Element | null): SelectionSnapshot {
  const ranges: SnapshotRange[] = [];
  const cmEditors = new Map<Element, DOMRect[]>();

  const recordEditor = (editor: Element | null) => {
    if (!editor || cmEditors.has(editor)) return;
    const rects = codeMirrorSelectionRects(editor);
    if (rects.length > 0) cmEditors.set(editor, rects);
  };

  recordEditor(targetEl?.closest('.cm-editor') ?? null);

  const selection = doc.getSelection();
  if (
    selection &&
    !selection.isCollapsed &&
    selection.rangeCount > 0 &&
    selection.toString().length > 0
  ) {
    for (let i = 0; i < selection.rangeCount; i++) {
      const range = selection.getRangeAt(i);
      if (range.collapsed) continue;
      const editor = codeMirrorEditorForNode(range.commonAncestorContainer);
      recordEditor(editor);
      ranges.push({ range: range.cloneRange(), rects: rangeRects(range), editor });
    }
  }

  return { ranges, cmEditors };
}

function isContextualPress(event: MouseEvent): boolean {
  if (event.button === 2) return true;
  // macOS Control+primary-click opens the contextual menu and triggers
  // WebKit's `shouldSelectOnContextualMenuClick` before `contextmenu`.
  return event.button === 0 && event.ctrlKey && !event.metaKey && !event.altKey;
}

/**
 * Tracks the pre-existing selection on secondary-button and macOS Control-click
 * presses before WebKit's native `shouldSelectOnContextualMenuClick` selects
 * the word/link under the pointer and dispatches `contextmenu`.
 */
function ensurePreContextTracker() {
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
    // `mousedown` follows `pointerdown` for the same contextual press; preserve
    // the earliest snapshot captured before any native contextual word selection.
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
    const snapshot = captureSelectionSnapshot(doc, targetElement(targetNode));
    preContextSnapshot = {
      ...snapshot,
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

function isTargetInRange(
  targetNode: Node,
  targetEl: Element | null,
  range: Range,
  rangeEditor: Element | null,
  hasHitRect: boolean,
): boolean {
  try {
    if (range.intersectsNode(targetNode)) return true;
  } catch {
    // Detached or cross-document node.
  }
  // CodeMirror 6 draws selection backgrounds in `.cm-selectionLayer`, a sibling
  // of `.cm-content` inside `.cm-scroller`, so right-clicking a highlighted
  // region outside `.cm-content` can target `.cm-selectionBackground`,
  // `.cm-selectionLayer`, or `.cm-scroller`.
  if (targetEl && !targetEl.closest('.cm-content')) {
    const targetEditor = targetEl.closest('.cm-editor');
    if (targetEditor && targetEditor === rangeEditor) {
      if (targetEl.closest('.cm-selectionLayer, .cm-selectionBackground')) return true;
      if (hasHitRect && targetEl.closest('.cm-scroller')) return true;
    }
  }
  return false;
}

function isMouseContextEvent(event: Event): event is MouseEvent {
  return 'clientX' in event && 'clientY' in event;
}

function resolveSnapshotForContextMenu(
  event: Event,
  doc: Document,
  targetEl: Element | null,
  hasPointerCoords: boolean,
): SelectionSnapshot {
  if (preContextSnapshot) {
    const pointerMismatch =
      !hasPointerCoords && (preContextSnapshot.clientX !== 0 || preContextSnapshot.clientY !== 0);
    if (
      !pointerMismatch &&
      (preContextSnapshot.consumedEvent === null || preContextSnapshot.consumedEvent === event)
    ) {
      preContextSnapshot.consumedEvent = event;
      schedulePreContextReset();
      return preContextSnapshot;
    }
    // A different `contextmenu` event (or keyboard request at (0, 0)) arrived
    // without its own contextual press; drop the stale snapshot.
    clearPreContextSnapshot();
  }
  return captureSelectionSnapshot(doc, targetEl);
}

/**
 * Whether a `contextmenu` event falls on an active pre-existing text selection
 * (in chat, rendered documents, file previews, diffs, or CodeMirror — editable,
 * read-only, or multi-selection). When `true`, custom JS menus and the document
 * context-menu guard must yield without calling `preventDefault()` so the native
 * OS / system context menu (Copy, Look Up, Translate, Speech, Services, etc.)
 * opens.
 *
 * On macOS WebKit, contextual clicks on unselected text automatically select the
 * word/link under the pointer before `contextmenu` fires; using the snapshot
 * captured on secondary-button / Control-click press prevents that auto-selection
 * from suppressing unselected custom menus (`Copy message`, `Copy code`,
 * `LinkContextMenu`).
 */
export function isContextMenuOnSelection(
  event: Event & Pick<MouseEvent, 'target' | 'clientX' | 'clientY'>,
): boolean {
  ensurePreContextTracker();
  const targetNode = event.target instanceof Node ? event.target : null;
  if (!targetNode) return false;
  const targetEl = targetElement(targetNode);
  if (targetEl?.closest(SELECTION_CHROME_EXCLUDE)) return false;

  const doc = targetNode.ownerDocument ?? document;
  const hasPointerCoords = event.clientX !== 0 || event.clientY !== 0;
  const snapshot = resolveSnapshotForContextMenu(event, doc, targetEl, hasPointerCoords);

  // 1. Check CodeMirror `.cm-selectionBackground` rectangles independently of
  //    the DOM Selection so secondary multi-selections (including when the main
  //    cursor is collapsed or on another line) hit-test accurately both inside
  //    `.cm-content` and on `.cm-selectionLayer`/`.cm-scroller`.
  const targetEditor = targetEl?.closest('.cm-editor') ?? null;
  if (
    targetEditor &&
    !targetEl?.closest('.cm-lp-block') &&
    targetEl?.closest('.cm-content, .cm-selectionLayer, .cm-selectionBackground, .cm-scroller')
  ) {
    const cmRects = snapshot.cmEditors.get(targetEditor);
    if (cmRects && cmRects.length > 0) {
      if (hasPointerCoords) {
        if (
          cmRects.some((rect) =>
            pointInRect(
              event.clientX,
              event.clientY,
              rect,
              SELECTION_HIT_SLOP_X,
              SELECTION_HIT_SLOP_Y,
            ),
          )
        ) {
          return true;
        }
      } else if (targetEl.closest('.cm-content, .cm-selectionLayer, .cm-selectionBackground')) {
        return true;
      }
    }
  }

  // 2. Check DOM Selection ranges.
  for (const entry of snapshot.ranges) {
    const { range, editor } = entry;
    const rects = [...entry.rects];
    if (editor) {
      const cmRects = snapshot.cmEditors.get(editor);
      if (cmRects) rects.push(...cmRects);
    }

    const hasHitRect =
      rects.length > 0 &&
      hasPointerCoords &&
      rects.some((rect) =>
        pointInRect(event.clientX, event.clientY, rect, SELECTION_HIT_SLOP_X, SELECTION_HIT_SLOP_Y),
      );

    if (!isTargetInRange(targetNode, targetEl, range, editor, hasHitRect)) continue;

    if (rects.length > 0 && hasPointerCoords) {
      if (hasHitRect) return true;
      continue;
    }

    // Without layout rects (headless jsdom) or with keyboard context menu at
    // (0, 0), DOM range intersection confirms the target belongs to the selection.
    return true;
  }

  return false;
}

/**
 * Prevents the WebView's default browser context menu (`Reload`, `Back`,
 * `Forward`) on unselected app chrome while allowing the native OS / system
 * context menu on editable controls (`input`, `textarea`, `contenteditable`)
 * and on active text selections. Returns an unsubscribe callback.
 */
export function installContextMenuGuard(root: EventTarget = document): () => void {
  ensurePreContextTracker();
  const listener = (event: Event) => {
    if (event.defaultPrevented) return;
    if (isEditableTarget(event.target)) return;
    if (isMouseContextEvent(event) && isContextMenuOnSelection(event)) return;
    event.preventDefault();
  };
  root.addEventListener('contextmenu', listener);
  return () => root.removeEventListener('contextmenu', listener);
}

/** Shared button handlers — each `undefined` literal appears once across `src/`. */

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

export interface ContentContextMenuHandle {
  handleContextMenu(event: ReactMouseEvent<HTMLElement>): void;
}

function resolveTargetActions(
  viewport: HTMLElement,
  target: Element,
  anchor: HTMLElement,
  fail: (error: unknown) => void,
): MenuAction[] {
  if (target.closest(SKIP_CONTEXT_CHROME)) return [];
  const actions: MenuAction[] = [];

  const codeBlock = target.closest('.markdown-code-block');
  if (codeBlock && viewport.contains(codeBlock)) {
    const code = codeBlockCopies.get(codeBlock)?.();
    if (code) {
      actions.push({
        label: 'Copy code',
        run: () => copyCodeClicked(() => copyShownText(code, anchor, fail)),
      });
    }
  } else {
    const toolPre = target.closest('.run-command, .run-output:not(.preview), .trace-field > pre');
    if (toolPre && viewport.contains(toolPre)) {
      const output = toolPre.textContent ?? '';
      if (output.trim()) {
        actions.push({
          label: toolPre.classList.contains('run-command') ? 'Copy command' : 'Copy output',
          run: () => copyToolOutputClicked(output, anchor, fail),
        });
      }
    }
  }

  const article = target.closest('article.message');
  if (article && viewport.contains(article)) {
    const message = messageCopies.get(article);
    if (message && message.text.trim()) {
      actions.push({
        label: 'Copy message',
        run: () => copyMessageClicked(message.text, anchor, message.fail, message.html?.()),
      });
    }
  }

  return actions;
}

/**
 * River Pilot's right-click menu for unselected content blocks in reading
 * surfaces (chat messages, fenced code blocks, and expanded tool commands or
 * outputs). Right-clicks on selected text yield without calling
 * `preventDefault()` so the native OS / system context menu opens instead.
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
  fail = report,
  label = 'Text actions',
}: {
  ref?: Ref<ContentContextMenuHandle>;
  scroller: RefObject<HTMLElement | null>;
  fail?(error: unknown): void;
  label?: string;
}) {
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
        // Yield to the native OS / system context menu when right-clicking selected text.
        if (isContextMenuOnSelection(event.nativeEvent)) {
          setOpen(undefined);
          return;
        }
        const viewport = scroller.current;
        const target = targetElement(event.target);
        if (!viewport || !target) return;

        const anchor = target instanceof HTMLElement ? target : (target.parentElement ?? viewport);
        const actions = resolveTargetActions(viewport, target, anchor, fail);
        if (actions.length === 0) {
          setOpen(undefined);
          return;
        }

        event.preventDefault();
        sequence.current += 1;
        setOpen({ seq: sequence.current, at: atPointer(event, target), actions });
      },
    }),
    [scroller, fail],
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
