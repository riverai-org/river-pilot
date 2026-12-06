import { memo, useContext, useMemo, useState } from 'react';
import { fileReference } from './fileReference';
import { ThreadRepositories } from './githubRepositories';
import { ThreadDirectory } from './hooks';
import { fileHost } from './hosts';
import { useThreadReferences } from './threadReferences';
import { Markdown } from './Markdown';
import { MessageAttachments } from './MessageAttachments';
import { MessageMeta } from './MessageMeta';
import { PrStatus } from './PrStatus';
import {
  exchangeRow,
  peerExcerpt,
  peerKindLabel,
  peerText,
  scriptName,
  type PeerRow,
} from './peerRows';
import { ThreadReference } from './ThreadReference';
import { RIVER_PILOT_SENDER } from './report';
import type { Item } from './types';
import {
  isLocalAbsolutePath,
  OPEN_MACHINE_FILE,
  workspacePath,
  type MachineFileRequest,
} from './workspace';

interface PeerProps {
  cwd?: string;
  openDocument?(path: string): void;
  fail(error: unknown): void;
  fork?(threadId: string, item: string): Promise<void>;
}

/** A request from another thread, or the final reply to one, as a collapsed
 * peer row. */
export const PeerExchange = memo(function PeerExchange({
  item,
  ...props
}: PeerProps & { item: Item }) {
  const row = useMemo(() => exchangeRow(item), [item]);
  return row ? <PeerMessage row={row} {...props} /> : null;
});

export const PeerMessage = memo(function PeerMessage({
  row,
  cwd,
  openDocument,
  fail,
  fork,
}: PeerProps & { row: PeerRow }) {
  const [expanded, setExpanded] = useState(false);
  const prStatus = row.items.findLast((item) => item.peer?.prStatus)?.peer?.prStatus;
  const kinds = row.exchange
    ? [row.exchange]
    : [...new Set(row.items.flatMap((item) => (item.peer ? [peerKindLabel[item.peer.kind]] : [])))];
  return (
    <article
      className={`message peer${row.exchange ? ` peer-${row.exchange}` : ''}`}
      data-item-id={row.id}
      data-scroll-items={row.items.map((item) => item.id).join(' ')}
    >
      <details
        className="trace peer-row"
        open={expanded}
        onToggle={(event) => setExpanded(event.currentTarget.open)}
      >
        <summary>
          <span className="message-from">
            {row.exchange === 'reply' ? '→ ' : row.exchange === 'request' ? '← ' : 'From '}
            {row.from === RIVER_PILOT_SENDER
              ? 'River Pilot'
              : (scriptName(row.from) ?? <ThreadReference id={row.from} />)}
          </span>
          {kinds.length > 0 && <span className="peer-kind">{kinds.join(' + ')}</span>}
          {row.items.length > 1 && <span className="peer-count">×{row.items.length}</span>}
          <span className="tool-subject">{peerExcerpt(peerText(row.shown))}</span>
        </summary>
        {expanded && (
          <div className="bubble expanded">
            <div className="user-text markdown">
              <PeerText row={row} cwd={cwd} openDocument={openDocument} />
            </div>
            {prStatus && <PrStatus text={prStatus} />}
            <MessageAttachments attachments={row.shown.attachments ?? []} fail={fail} />
            {row.items.length > 1 && (
              <ul className="peer-arrivals">
                {row.items.map((item) => (
                  <li key={item.id}>
                    {item.peer ? peerKindLabel[item.peer.kind] : 'message'}
                    {item.peer?.requestId ? ` · request ${item.peer.requestId}` : ''}
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </details>
      {expanded && <MessageMeta item={row.shown} fail={fail} fork={fork} />}
    </article>
  );
});

/**
 * A peer row's text, its references resolved as in the writer's chat: this thread wrote a reply,
 * and River Pilot or a script writes about this thread's work. An unknown thread's repository links
 * nothing. Shown only while the row is open, so a closed row follows no PR index.
 */
function PeerText({ row, cwd, openDocument }: Omit<PeerProps, 'fail' | 'fork'> & { row: PeerRow }) {
  const own = useContext(ThreadRepositories);
  const directory = useContext(ThreadDirectory);
  const writer =
    row.exchange !== 'reply' && row.from !== RIVER_PILOT_SENDER && !scriptName(row.from)
      ? row.from
      : undefined;
  const theirs = useThreadReferences(writer);
  const writerThread = writer ? directory.find((entry) => entry.id === writer) : undefined;
  const writerCwd = writerThread?.cwd
    ? workspacePath({ cwd: writerThread.cwd, remote: writerThread.remote })
    : undefined;
  const writerHost = writerThread ? (fileHost(writerThread) ?? null) : undefined;
  const openWriterDocument =
    writerCwd !== undefined && writerHost !== undefined
      ? (path: string) => {
          const ref = fileReference(path);
          if (!ref) return;
          const resolved =
            isLocalAbsolutePath(ref.path) ||
            ref.path === '~' ||
            ref.path.startsWith('~/') ||
            ref.path.startsWith('~\\')
              ? ref.path
              : `${writerCwd.replace(/[\\/]+$/, '')}/${ref.path.replace(/^\.[\\/]/, '')}`;
          window.dispatchEvent(
            new CustomEvent(OPEN_MACHINE_FILE, {
              detail: {
                path: resolved,
                host: writerHost,
                location: ref.location,
                threadId: writer,
              } satisfies MachineFileRequest,
            }),
          );
        }
      : openDocument;
  return (
    <Markdown
      text={row.shown.text}
      at={row.shown.at}
      breaks
      cwd={writerCwd ?? cwd}
      host={writerHost}
      threadId={writer}
      {...(writer ? theirs : own)}
      openDocument={openWriterDocument}
    />
  );
}
