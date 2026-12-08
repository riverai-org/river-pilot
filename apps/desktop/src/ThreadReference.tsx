import { useContext, useRef, useState, type ReactNode } from 'react';
import { isContextMenuOnSpanningLinkSelection } from './contextMenuGuard';
import { FileThread, OpenThread, ThreadTitles } from './hooks';
import { copyLinkReference, shouldIgnoreLinkClick } from './linkActions';
import { LinkContextMenu } from './LinkContextMenu';
import { report } from './report';
import { mentionToken } from './threadMentions';

/**
 * Follows a reference to a thread: in a message, in a trace, or a status
 * board's thread chip, each opening it its own way.
 */
export function followThreadReference(open: () => void) {
  open();
}

/** A chip naming another thread that opens it. A mention (`label`) shows the
 * label it was written with, so a rename never changes an old message; the
 * tooltip names the thread as it is now. */
export function ThreadReference({
  id,
  label,
  fallback,
  presentation,
  open,
  chatLink = false,
}: {
  id: string;
  label?: string;
  /** Shown as plain text when a bare `thread:<uuid>` does not match a known thread. */
  fallback?: ReactNode;
  presentation?: { label: string; title: string };
  open?(id: string): void;
  /** A link in a message of a thread's chat: its click is reported as `link_opened`, not as
   * the `thread_reference` button. */
  chatLink?: boolean;
}) {
  const titles = useContext(ThreadTitles);
  const openThread = useContext(OpenThread);
  const surfaceThread = useContext(FileThread);
  const anchorRef = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  const mention = label !== undefined;
  const currentTitle = titles[id];
  if (!currentTitle && !open && fallback !== undefined) return fallback;
  const disabled = open ? false : !currentTitle || !openThread;
  const title =
    mention && label
      ? label
      : currentTitle
        ? mention
          ? `@${currentTitle}`
          : currentTitle
        : 'Unavailable thread';
  const shownLabel = presentation?.label ?? title;
  const referenceTitle = currentTitle || label?.replace(/^@/, '') || id;
  const reference = mentionToken({ id, title: referenceTitle });
  const hoverDest =
    mention && currentTitle && shownLabel !== `@${currentTitle}` ? currentTitle : undefined;
  const activate = () => {
    if (disabled) return;
    const follow = () => (open ?? openThread)?.(id);
    if (!chatLink) return followThreadReference(follow);
    follow();
  };
  return (
    <>
      <button
        ref={anchorRef}
        type="button"
        draggable={false}
        className={mention ? 'message-reference thread-mention' : 'message-reference'}
        data-link-kind="thread"
        data-link-id={id}
        data-link-copy={reference}
        data-link-copy-kind="reference"
        data-link-dest={hoverDest}
        data-link-thread={surfaceThread}
        disabled={disabled}
        title={
          presentation?.title ??
          (currentTitle || open ? `Open ${currentTitle || label}` : `Unavailable thread: ${id}`)
        }
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          if (shouldIgnoreLinkClick(event.nativeEvent)) return;
          if (event.altKey) {
            void copyLinkReference(reference, anchorRef.current).catch(
              (err) => void report(err, surfaceThread),
            );
            return;
          }
          activate();
        }}
        onContextMenu={(event) => {
          if (isContextMenuOnSpanningLinkSelection(event.currentTarget, event)) return;
          event.preventDefault();
          event.stopPropagation();
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        <span>{shownLabel}</span>
      </button>
      {menu && (
        <LinkContextMenu
          x={menu.x}
          y={menu.y}
          anchor={anchorRef}
          target={{
            kind: 'thread',
            id,
            title: referenceTitle,
            threadId: surfaceThread,
            open: activate,
          }}
          onClose={() => setMenu(undefined)}
        />
      )}
    </>
  );
}
