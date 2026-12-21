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
  peerLabel,
  peerText,
  scriptName,
  type PeerRow,
} from './peerRows';
import { shouldOfferReader } from './readerStore';
import { ThreadReference } from './ThreadReference';
import { RIVER_PILOT_SENDER } from './report';
import { CutText } from './transcriptView';
import { ChatTextDirection, chatDir } from './chatTypography';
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
  openInReader?(item: Item): void;
  defaultExpanded?: boolean;
  fail(error: unknown): void;
  fork?(threadId: string, item: string): Promise<void>;
}

/** A request from another thread, or this thread's reply to one. */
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
  openInReader,
  defaultExpanded = false,
  fail,
  fork,
}: PeerProps & { row: PeerRow }) {
  const [userExpanded, setUserExpanded] = useState<boolean | undefined>(undefined);
  const isReply = row.exchange === 'reply';
  const expanded = isReply ? (userExpanded ?? defaultExpanded) : (userExpanded ?? false);
  const cut = useContext(CutText);
  const dir = chatDir(useContext(ChatTextDirection));

  const prStatus = row.items.findLast((item) => item.peer?.prStatus)?.peer?.prStatus;
  const senderLabel =
    row.from === RIVER_PILOT_SENDER
      ? 'River Pilot'
      : (scriptName(row.from) ?? <ThreadReference id={row.from} />);

  if (isReply) {
    const offerReader =
      !cut && !!openInReader && row.shown.state === 'complete' && shouldOfferReader(row.shown.text);
    return (
      <article
        className={`message peer peer-reply${expanded ? ' expanded' : ' folded'}`}
        data-item-id={row.id}
        data-scroll-items={row.items.map((item) => item.id).join(' ')}
      >
        <div className="peer-reply-header">
          <button
            type="button"
            className="peer-reply-toggle"
            data-find-skip=""
            aria-expanded={expanded}
            aria-label={expanded ? 'Collapse reply' : 'Expand reply'}
            title={expanded ? 'Collapse reply' : 'Expand reply'}
            onClick={() => setUserExpanded(!expanded)}
          >
            <svg
              className="peer-reply-chevron"
              viewBox="0 0 10 10"
              width="9"
              height="9"
              aria-hidden="true"
            >
              <path
                d={expanded ? 'M2 3.5 5 6.5 8 3.5' : 'M3.5 2 6.5 5 3.5 8'}
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
          <span className="message-from" data-find-skip="">
            → {senderLabel}
          </span>
          <span className="peer-kind" data-find-skip="">
            reply
          </span>
          {!expanded && (
            <button
              type="button"
              className="peer-reply-excerpt"
              onClick={() => setUserExpanded(true)}
            >
              <span className="tool-subject">{peerExcerpt(peerText(row.shown))}</span>
            </button>
          )}
          {expanded && offerReader && (
            <button
              type="button"
              className="open-reader-button"
              data-find-skip=""
              onClick={() => openInReader(row.shown)}
              title="Open in full-width Document Reader"
            >
              <span>Open in Reader</span>
              <svg
                viewBox="0 0 14 14"
                width="11"
                height="11"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.3"
                strokeLinecap="round"
                strokeLinejoin="round"
                aria-hidden="true"
              >
                <path d="M8.5 2H12v3.5M12 2 7.5 6.5M5.5 12H2V8.5M2 12l4.5-4.5" />
              </svg>
            </button>
          )}
        </div>
        {expanded && (
          <>
            <div className="markdown" dir={dir}>
              <PeerText row={row} cwd={cwd} openDocument={openDocument} breaks={false} />
            </div>
            {prStatus && <PrStatus text={prStatus} />}
            <MessageAttachments attachments={row.shown.attachments ?? []} fail={fail} />
            <MessageMeta item={row.shown} fail={fail} fork={fork} openInReader={openInReader} />
          </>
        )}
      </article>
    );
  }

  const kinds = row.exchange
    ? [row.exchange]
    : [...new Set(row.items.flatMap((item) => (item.peer ? [peerLabel(item.peer)] : [])))];
  return (
    <article
      className={`message peer${row.exchange ? ` peer-${row.exchange}` : ''}`}
      data-item-id={row.id}
      data-scroll-items={row.items.map((item) => item.id).join(' ')}
    >
      <details
        className="trace peer-row"
        open={expanded}
        onToggle={(event) => setUserExpanded(event.currentTarget.open)}
      >
        <summary>
          <span className="message-from">
            {row.exchange === 'request' ? '← ' : 'From '}
            {senderLabel}
          </span>
          {kinds.length > 0 && <span className="peer-kind">{kinds.join(' + ')}</span>}
          {row.items.length > 1 && <span className="peer-count">×{row.items.length}</span>}
          <span className="tool-subject">{peerExcerpt(peerText(row.shown))}</span>
        </summary>
        {expanded && (
          <>
            <div className="bubble expanded">
              <div className="user-text markdown" dir={dir}>
                <PeerText row={row} cwd={cwd} openDocument={openDocument} breaks />
              </div>
              {prStatus && <PrStatus text={prStatus} />}
              {row.items.length > 1 && (
                <ul className="peer-arrivals">
                  {row.items.map((item) => (
                    <li key={item.id}>
                      {item.peer ? peerLabel(item.peer) : 'message'}
                      {item.peer?.requestId ? ` · request ${item.peer.requestId}` : ''}
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <MessageAttachments attachments={row.shown.attachments ?? []} fail={fail} />
          </>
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
function PeerText({
  row,
  cwd,
  openDocument,
  breaks,
}: Omit<PeerProps, 'fail' | 'fork' | 'openInReader' | 'defaultExpanded'> & {
  row: PeerRow;
  breaks: boolean;
}) {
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
      breaks={breaks}
      cwd={writerCwd ?? cwd}
      host={writerHost}
      threadId={writer}
      {...(writer ? theirs : own)}
      streaming={row.shown.state === 'running' || row.shown.state === 'pending'}
      openDocument={openWriterDocument}
    />
  );
}
