import {
  Fragment,
  useEffect,
  useEffectEvent,
  useId,
  useRef,
  useState,
  type KeyboardEvent,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import { ContextMenu } from './ContextMenu';
import { claimEscape, useDismiss } from './hooks';

/** One item of an `ActionMenu`; `separator` draws a rule above it. */
export interface MenuAction {
  label: string;
  run(): void;
  separator?: boolean;
  /** Why the item cannot be chosen now; it shows disabled with this as its tooltip. */
  unavailable?: string;
  /** A status dot before the label, as `status-dot` classes it. */
  dot?: string;
  /** An icon before the label: an SVG path in a 20×20 box. */
  icon?: string;
  /** The key that does the same, shown after the label. */
  shortcut?: string;
  /** Optional keydown matcher for the advertised shortcut while a selection-preserving menu is open. */
  matchesShortcut?(event: globalThis.KeyboardEvent): boolean;
  /** The item is what the window shows now; the menu opens on it. */
  current?: boolean;
}

/** Where an `ActionMenu` opens, and the element it was opened from. */
export interface MenuPlace {
  x: number;
  y: number;
  from: Element;
  /** The menu's right edge is at `x`, not its left. */
  end?: boolean;
}

/** A menu opened by a button: below its left edge. */
export function below(button: Element): MenuPlace {
  const box = button.getBoundingClientRect();
  return { x: box.left, y: box.bottom + 4, from: button };
}

/** A menu opened by a button at the end of a row: below it, their right edges in line. */
export function belowEnd(button: Element): MenuPlace {
  const box = button.getBoundingClientRect();
  return { x: box.right, y: box.bottom + 4, from: button, end: true };
}

/** A menu opened by a right-click on `from`, at the pointer. */
export function atPointer(event: { clientX: number; clientY: number }, from: Element): MenuPlace {
  return { x: event.clientX, y: event.clientY, from };
}

/**
 * A menu of actions on content the window shows. It opens with its first
 * item focused; arrows, Home and End move between items. Choosing an item,
 * Escape or a click elsewhere closes it, and focus goes back where it was.
 * It opens inside the modal dialog that holds the content, if one does,
 * since everything outside an open modal is inert.
 */
/** Clones the document's non-collapsed selection ranges so focus moves can restore them. */
function snapshotSelection(): Range[] {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return [];
  const ranges: Range[] = [];
  for (let i = 0; i < selection.rangeCount; i++) {
    ranges.push(selection.getRangeAt(i).cloneRange());
  }
  return ranges;
}

/** Restores previously cloned selection ranges that are still connected to the document. */
function restoreSelection(ranges: Range[]) {
  if (!ranges.length) return;
  const connected = ranges.filter(
    (range) => range.startContainer.isConnected && range.endContainer.isConnected,
  );
  if (!connected.length) return;
  const selection = document.getSelection();
  if (!selection) return;
  selection.removeAllRanges();
  for (const range of connected) selection.addRange(range);
}

function hasEditableSelection(target: EventTarget | null): boolean {
  if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) {
    return (
      target.selectionStart !== null &&
      target.selectionEnd !== null &&
      target.selectionStart !== target.selectionEnd
    );
  }
  if (
    target instanceof HTMLElement &&
    (target.isContentEditable || Boolean(target.closest('.cm-content[contenteditable="true"]')))
  ) {
    const sel = target.ownerDocument.getSelection();
    return Boolean(
      sel &&
      !sel.isCollapsed &&
      sel.anchorNode &&
      sel.focusNode &&
      target.contains(sel.anchorNode) &&
      target.contains(sel.focusNode),
    );
  }
  return false;
}

/** Runs `changeFocus` while preserving any active document text selection (e.g. in WebKitGTK). */
function focusPreservingSelection(changeFocus: () => void) {
  const saved = snapshotSelection();
  changeFocus();
  restoreSelection(saved);
}

export function ActionMenu({
  at,
  label,
  actions,
  close,
  toggle,
  className,
  preserveSelection = false,
}: {
  at: MenuPlace;
  label: string;
  actions: MenuAction[];
  close(): void;
  /** The button that opens and closes the menu: pressing it is not a press outside. */
  toggle?: RefObject<HTMLElement | null>;
  className?: string;
  /** Keep the document's text selection intact when opening, navigating, or clicking an item. */
  preserveSelection?: boolean;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const menuId = useId();
  const [active, setActive] = useState(-1);
  const activeRef = useRef(-1);
  const ranAction = useRef(false);
  const dismissedSelection = useRef<Range[]>([]);
  const preservedSelection = useRef<Range[]>([]);
  const postActionSelection = useRef<Range[]>([]);
  const setActiveItem = (index: number) => {
    activeRef.current = index;
    setActive(index);
  };
  useDismiss(true, toggle ? [menu, toggle] : menu, close);
  useEffect(() => {
    const previous = document.activeElement;
    if (preserveSelection) {
      preservedSelection.current = snapshotSelection();
    } else {
      (
        menu.current?.querySelector<HTMLElement>('[role="menuitem"][aria-current="true"]') ??
        menu.current?.querySelector<HTMLElement>('[role="menuitem"]:not([aria-disabled="true"])')
      )?.focus();
    }
    return () => {
      // Restore focus when closing the menu leaves focus nowhere (for example when the
      // focused menu container or item unmounts). In selection-preserving mode, keep any
      // surviving text selection intact across focus restoration and WebKit post-click
      // button focus unless the chosen action deliberately cleared the selection.
      const current = document.activeElement;
      const saved = dismissedSelection.current;
      const afterAction = postActionSelection.current;
      if (
        previous instanceof HTMLElement &&
        previous.isConnected &&
        current !== previous &&
        (!current || current === document.body || !current.isConnected)
      ) {
        if (preserveSelection) {
          const ranges = ranAction.current
            ? afterAction
            : saved.length
              ? saved
              : snapshotSelection();
          previous.focus({ preventScroll: true });
          restoreSelection(ranges);
        } else {
          previous.focus({ preventScroll: true });
        }
      } else if (preserveSelection) {
        if (
          ranAction.current &&
          afterAction.length > 0 &&
          (document.getSelection()?.isCollapsed ?? true)
        ) {
          restoreSelection(afterAction);
        } else if (!ranAction.current && saved.length) {
          restoreSelection(saved);
        }
      }
    };
  }, [preserveSelection]);
  const onPreservedKey = useEffectEvent((event: globalThis.KeyboardEvent) => {
    // Capture-phase handling for selection-preserving menus:
    // - Escape closes only this menu before any surrounding lightbox.
    // - Enter/Space are always consumed while the menu is open (even with modifiers or when
    //   no item is active) so activation keys never leak to an underlying focused composer.
    // - Arrow/Home/End focus the menu container once (preserving cloned selection ranges) and
    //   expose the active item via `aria-activedescendant` + `data-active`.
    if (claimEscape(event)) {
      event.stopPropagation();
      dismissedSelection.current = snapshotSelection();
      close();
      return;
    }
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      event.stopPropagation();
      if (event.metaKey || event.ctrlKey || event.altKey || activeRef.current < 0) return;
      const chosen = actions[activeRef.current];
      if (!chosen || chosen.unavailable !== undefined) return;
      ranAction.current = true;
      close();
      chosen.run();
      postActionSelection.current = snapshotSelection();
      return;
    }
    const shortcutMatch = actions.find(
      (action) => action.unavailable === undefined && action.matchesShortcut?.(event),
    );
    if (shortcutMatch) {
      if (hasEditableSelection(event.target)) {
        close();
        return;
      }
      event.preventDefault();
      event.stopImmediatePropagation();
      ranAction.current = true;
      close();
      shortcutMatch.run();
      postActionSelection.current = snapshotSelection();
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey) {
      if (!['Meta', 'Control', 'Alt', 'Shift'].includes(event.key)) close();
      return;
    }
    const enabled = actions.flatMap((action, index) =>
      action.unavailable === undefined ? [index] : [],
    );
    if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {
      event.preventDefault();
      event.stopPropagation();
      if (!enabled.length) return;
      if (menu.current && document.activeElement !== menu.current) {
        focusPreservingSelection(() => menu.current?.focus({ preventScroll: true }));
      }
      const pos = enabled.indexOf(activeRef.current);
      const next =
        event.key === 'ArrowDown'
          ? pos < 0
            ? enabled[0]
            : enabled[(pos + 1) % enabled.length]
          : event.key === 'ArrowUp'
            ? pos < 0
              ? enabled[enabled.length - 1]
              : enabled[(pos - 1 + enabled.length) % enabled.length]
            : event.key === 'Home'
              ? enabled[0]
              : enabled[enabled.length - 1];
      setActiveItem(next);
    }
  });
  const onExternalFocusOrInput = useEffectEvent((event: Event) => {
    const target = event.target;
    if (target instanceof Node && menu.current?.contains(target)) return;
    close();
  });
  useEffect(() => {
    if (!preserveSelection) return;
    const listener = (event: globalThis.KeyboardEvent) => onPreservedKey(event);
    const dismissOutside = (event: Event) => onExternalFocusOrInput(event);
    window.addEventListener('keydown', listener, true);
    document.addEventListener('focusin', dismissOutside, true);
    document.addEventListener('input', dismissOutside, true);
    return () => {
      window.removeEventListener('keydown', listener, true);
      document.removeEventListener('focusin', dismissOutside, true);
      document.removeEventListener('input', dismissOutside, true);
    };
  }, [preserveSelection]);
  const move = (event: KeyboardEvent<HTMLDivElement>) => {
    // Escape closes this menu only, before a lightbox around it hears the key.
    if (claimEscape(event.nativeEvent)) {
      close();
      return;
    }
    const items = [
      ...event.currentTarget.querySelectorAll<HTMLElement>(
        '[role="menuitem"]:not([aria-disabled="true"])',
      ),
    ];
    const current = items.indexOf(document.activeElement as HTMLElement);
    if ((event.key === 'Enter' || event.key === ' ') && current >= 0) {
      event.preventDefault();
      event.stopPropagation();
      items[current].click();
      return;
    }
    const next =
      event.key === 'ArrowDown'
        ? (current + 1) % items.length
        : event.key === 'ArrowUp'
          ? (current - 1 + items.length) % items.length
          : event.key === 'Home'
            ? 0
            : event.key === 'End'
              ? items.length - 1
              : undefined;
    if (next === undefined) return;
    event.preventDefault();
    items[next]?.focus();
  };
  return createPortal(
    <div
      className="action-menu"
      onKeyDown={preserveSelection ? undefined : move}
      onPointerDown={
        preserveSelection
          ? () => {
              const current = snapshotSelection();
              if (current.length > 0) preservedSelection.current = current;
            }
          : undefined
      }
      onMouseDown={
        preserveSelection
          ? (event) => {
              event.preventDefault();
              const current = snapshotSelection();
              if (current.length > 0) preservedSelection.current = current;
            }
          : undefined
      }
    >
      <ContextMenu
        ref={menu}
        x={at.x}
        y={at.y}
        end={at.end}
        label={label}
        className={className}
        tabIndex={preserveSelection ? -1 : undefined}
        activeDescendant={preserveSelection && active >= 0 ? `${menuId}-${active}` : undefined}
      >
        {actions.map((action, index) => (
          <Fragment key={action.label}>
            {action.separator && <hr />}
            <button
              id={preserveSelection ? `${menuId}-${index}` : undefined}
              role="menuitem"
              tabIndex={-1}
              aria-current={action.current || undefined}
              aria-disabled={action.unavailable !== undefined}
              data-active={preserveSelection && active === index ? 'true' : undefined}
              title={action.unavailable}
              onMouseEnter={
                preserveSelection && action.unavailable === undefined
                  ? () => setActiveItem(index)
                  : undefined
              }
              onMouseLeave={preserveSelection ? () => setActiveItem(-1) : undefined}
              onClick={() => {
                if (action.unavailable !== undefined) return;
                if (
                  preserveSelection &&
                  preservedSelection.current.length > 0 &&
                  (document.getSelection()?.isCollapsed ?? true)
                ) {
                  restoreSelection(preservedSelection.current);
                }
                preservedSelection.current = [];
                ranAction.current = true;
                close();
                action.run();
                if (preserveSelection) {
                  postActionSelection.current = snapshotSelection();
                }
              }}
            >
              {action.dot && <span className={`status-dot ${action.dot}`} aria-hidden="true" />}
              {action.icon && (
                <svg viewBox="0 0 20 20" aria-hidden="true">
                  <path d={action.icon} />
                </svg>
              )}
              {action.label}
              {action.shortcut && <kbd>{action.shortcut}</kbd>}
            </button>
          </Fragment>
        ))}
      </ContextMenu>
    </div>,
    at.from.closest('dialog[open]') ?? document.body,
  );
}
