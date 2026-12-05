import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { useFileDropZone, type FileDropTarget } from './fileDrop';
import { SPLIT_PANE_MIN, dividerRatio, type SplitSide } from './splitView';
import { TitleWarp } from './ThreadLabel';
import type { Thread, Warp } from './types';

export type ThreadPaneSpec = {
  thread: Thread;
  /** Absent when the thread is shown on its own. */
  side?: SplitSide;
  focused: boolean;
  /** The thread's warp, named ahead of its title in a split. */
  warp?: Warp;
};

type RenderChat = (
  thread: Thread,
  focused: boolean,
  fileDrop?: (target: FileDropTarget) => () => void,
) => ReactNode;

/**
 * The main area's chats: one thread, or two side by side with a divider.
 * Panes keep one DOM order (by thread id) and are placed by grid column, so
 * swapping sides or replacing one pane never moves the other pane's
 * transcript and its scroll position stays put.
 */
export function ThreadPanes({
  panes,
  ratio,
  focus,
  close,
  swap,
  setRatio,
  chat,
}: {
  panes: ThreadPaneSpec[];
  ratio: number;
  focus(thread: string): void;
  /** A pane header's Close and Swap: the split's own click handlers, which report them (`usage.ts`). */
  close(side: SplitSide): void;
  swap(): void;
  setRatio(ratio: number): void;
  chat: RenderChat;
}) {
  const split = panes.length === 2;
  const row = useRef<HTMLDivElement>(null);
  const endResize = useRef<(() => void) | undefined>(undefined);
  useEffect(() => {
    if (!split) return;
    window.addEventListener('keydown', trackTab, true);
    return () => {
      window.removeEventListener('keydown', trackTab, true);
      endResize.current?.();
    };
  }, [split]);
  const columns = (value: number) =>
    `minmax(min(${SPLIT_PANE_MIN}px, calc(50% - 1px)), ${value}fr) 1px minmax(min(${SPLIT_PANE_MIN}px, calc(50% - 1px)), ${1 - value}fr)`;
  function resize(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || !event.isPrimary || !row.current) return;
    event.preventDefault();
    endResize.current?.();
    const handle = event.currentTarget;
    const element = row.current;
    const pointer = event.pointerId;
    handle.setPointerCapture(pointer);
    const shield = document.createElement('div');
    shield.className = 'resize-shield';
    document.body.append(shield);
    document.body.classList.add('resizing');
    handle.dataset.dragging = '';
    let next = ratio;
    const drag = (e: PointerEvent) => {
      if (e.pointerId !== pointer) return;
      const box = element.getBoundingClientRect();
      next = dividerRatio(e.clientX - box.left, box.width);
      element.style.gridTemplateColumns = columns(next);
    };
    const cleanup = () => {
      window.removeEventListener('pointermove', drag);
      window.removeEventListener('pointerup', endPointer);
      window.removeEventListener('pointercancel', endPointer);
      window.removeEventListener('blur', finish);
      handle.removeEventListener('lostpointercapture', endPointer);
      document.body.classList.remove('resizing');
      delete handle.dataset.dragging;
      shield.remove();
      endResize.current = undefined;
      if (handle.hasPointerCapture(pointer)) handle.releasePointerCapture(pointer);
    };
    const finish = () => {
      cleanup();
      setRatio(next);
    };
    const endPointer = (e: PointerEvent) => {
      if (e.pointerId === pointer) finish();
    };
    endResize.current = cleanup;
    window.addEventListener('pointermove', drag);
    window.addEventListener('pointerup', endPointer);
    window.addEventListener('pointercancel', endPointer);
    window.addEventListener('blur', finish);
    handle.addEventListener('lostpointercapture', endPointer);
  }
  return (
    <div
      className="thread-panes"
      data-split={split || undefined}
      ref={row}
      style={split ? { gridTemplateColumns: columns(ratio) } : undefined}
    >
      {[...panes]
        .sort((a, b) => a.thread.id.localeCompare(b.thread.id))
        .map((pane) => (
          <ThreadPane
            key={pane.thread.id}
            pane={pane}
            split={split}
            focus={focus}
            close={close}
            swap={swap}
            chat={chat}
          />
        ))}
      {split && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize split view"
          aria-valuemin={10}
          aria-valuemax={90}
          aria-valuenow={Math.round(ratio * 100)}
          title="Drag to resize · double-click to share evenly"
          tabIndex={0}
          className="split-divider"
          onPointerDown={resize}
          onDoubleClick={() => {
            if (row.current) row.current.style.gridTemplateColumns = columns(0.5);
            setRatio(0.5);
          }}
          onKeyDown={(event) => {
            const step = event.key === 'ArrowLeft' ? -0.05 : event.key === 'ArrowRight' ? 0.05 : 0;
            if (!step) return;
            event.preventDefault();
            const box = row.current!.getBoundingClientRect();
            setRatio(dividerRatio((ratio + step) * box.width, box.width));
          }}
        />
      )}
    </div>
  );
}

/**
 * Whether a Tab key press is moving the focus now. Focus that arrives in a
 * pane during one came from the user and focuses that pane; focus a
 * component moves on its own (an autofocus, a reopened editor) never does.
 */
let tabbing = false;
function trackTab(event: KeyboardEvent) {
  if (event.key !== 'Tab') return;
  tabbing = true;
  setTimeout(() => {
    tabbing = false;
  });
}

/** Where a pane's chat registers itself for files dropped on the pane. */
function dropSlot() {
  const target: { current: FileDropTarget | null } = { current: null };
  return {
    target,
    register(next: FileDropTarget) {
      target.current = next;
      return () => {
        if (target.current === next) target.current = null;
      };
    },
  };
}

function ThreadPane({
  pane,
  split,
  focus,
  close,
  swap,
  chat,
}: {
  pane: ThreadPaneSpec;
  split: boolean;
  focus(thread: string): void;
  close(side: SplitSide): void;
  swap(): void;
  chat: RenderChat;
}) {
  const { thread, side, focused, warp } = pane;
  // Each pane of a split takes the files dropped on it; a single thread
  // keeps the conversation-wide drop zone.
  const [slot] = useState(dropSlot);
  const zone = useFileDropZone(slot.target);
  // Swap and Close act on the split, not on this pane's thread.
  const focusFrom = (event: React.SyntheticEvent) => {
    if (!(event.target as Element).closest('.split-pane-button')) focus(thread.id);
  };
  const style: CSSProperties | undefined =
    split && side ? { gridColumn: side === 'left' ? 1 : 3 } : undefined;
  return (
    <section
      className="thread-pane"
      data-lightbox-scope=""
      aria-label={split ? `${thread.title}, ${side} pane${focused ? ', focused' : ''}` : undefined}
      data-pane-thread={thread.id}
      data-side={split ? side : undefined}
      data-focused={focused || undefined}
      style={style}
      // Pressing in a pane focuses it at once; a click that came without a
      // press first (keyboard activation, WebDriver) focuses it too.
      onPointerDownCapture={split && !focused ? focusFrom : undefined}
      onClickCapture={split && !focused ? focusFrom : undefined}
      // Tabbing into a pane focuses it too; focus moved there by code does not.
      onFocusCapture={
        split && !focused
          ? (event) => {
              if (tabbing) focusFrom(event);
            }
          : undefined
      }
      {...(split ? zone : {})}
    >
      {split && side && (
        <div className="split-pane-bar">
          {/* Reads follow the focus, as the host reads only the selected thread. */}
          {!focused && thread.unread && (
            <span className="split-pane-unread" role="img" aria-label="Unread" />
          )}
          <TitleWarp warp={warp} />
          <span className={`split-pane-title${thread.untitled ? ' untitled' : ''}`}>
            {thread.title}
          </span>
          <button
            type="button"
            className="split-pane-button"
            aria-label="Swap sides"
            title="Swap sides"
            onClick={() => swap()}
          >
            <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
              <path
                d="M2.5 5.5h10m-2.5-3 3 3-3 3M13.5 10.5h-10m2.5-3-3 3 3 3"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.2"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
          <button
            type="button"
            className="split-pane-button"
            aria-label="Close pane"
            title="Close pane"
            onClick={() => close(side)}
          >
            <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
              <path
                d="m4 4 8 8M12 4l-8 8"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.2"
                strokeLinecap="round"
              />
            </svg>
          </button>
        </div>
      )}
      {chat(thread, focused, split ? slot.register : undefined)}
    </section>
  );
}
