import { memo, useCallback, useContext, useLayoutEffect, useRef, type ReactNode } from 'react';
import { copyMessageClicked, registerMessageCopy } from './ContentContextMenu';
import { shouldOfferReader } from './readerStore';
import { elementRichHtml, markdownToRichHtml, messageMarkdownBody } from './richCopy';
import { CutText } from './transcriptView';
import { Timestamp } from './Timestamp';
import type { Item } from './types';

export const MessageMeta = memo(function MessageMeta({
  item,
  text = item.text,
  forkAt,
  fail,
  fork,
  openInReader,
  mark,
}: {
  item: Item;
  /** Shown at the row's end at all times, while the rest waits for a hover: the delivery mark. */
  mark?: ReactNode;
  text?: string;
  /** The message a fork starts from when it is not `item`, such as a question row's answer. */
  forkAt?: string;
  fail(error: unknown): void;
  fork?(threadId: string, item: string, from?: Element): Promise<void>;
  openInReader?(item: Item): void;
}) {
  const cut = useContext(CutText);
  const meta = useRef<HTMLDivElement>(null);
  const messageHtml = useCallback((): string | undefined => {
    if (
      item.kind === 'error' ||
      item.kind === 'approval' ||
      item.kind === 'tool' ||
      item.kind === 'question'
    ) {
      return undefined;
    }
    const article = meta.current?.closest('article.message');
    if (article) {
      const body = messageMarkdownBody(article);
      if (body) return elementRichHtml(body);
      if (article.classList.contains('answer')) return undefined;
    }
    return markdownToRichHtml(text, { breaks: item.kind === 'user' || item.kind === 'peer' });
  }, [item.kind, text]);
  useLayoutEffect(() => {
    if (cut || !text.trim()) return;
    const article = meta.current?.closest('article.message');
    if (!article) return;
    return registerMessageCopy(article, { text, html: messageHtml, fail });
  }, [cut, text, messageHtml, fail]);
  const forkFrom =
    forkAt ??
    (item.state === 'complete' && (item.kind === 'user' || item.kind === 'assistant')
      ? item.id
      : undefined);
  const canOpenReader =
    !cut &&
    !!openInReader &&
    item.kind === 'assistant' &&
    item.state === 'complete' &&
    shouldOfferReader(text);
  return (
    // Hidden until hovered, all but its mark, and not the message: find skips it.
    <div className="message-meta" data-find-skip="" ref={meta}>
      <Timestamp at={item.at} />
      {!cut && (
        <button
          className="copy-message"
          aria-label="Copy message"
          title="Copy"
          onClick={(event) => {
            copyMessageClicked(text, event.currentTarget, fail, messageHtml());
          }}
        >
          <CopyIcon />
        </button>
      )}
      {fork && forkFrom && (
        <button
          className="fork-message"
          aria-label="Fork from this message"
          title="Fork from here"
          onClick={(event) => {
            void fork(item.threadId, forkFrom, event.currentTarget).catch(fail);
          }}
        >
          <svg
            viewBox="0 0 14 14"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M4 10V4m0 4h3a3 3 0 0 0 3-3V4" />
            <circle cx="4" cy="2.5" r="1.5" />
            <circle cx="10" cy="2.5" r="1.5" />
            <circle cx="4" cy="11.5" r="1.5" />
          </svg>
        </button>
      )}
      {canOpenReader && (
        <button
          type="button"
          className="open-reader-meta"
          aria-label="Open in Reader"
          title="Open in Reader"
          onClick={() => openInReader(item)}
        >
          <svg
            viewBox="0 0 14 14"
            width="12"
            height="12"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M8.5 2H12v3.5M12 2 7.5 6.5M5.5 12H2V8.5M2 12l4.5-4.5" />
          </svg>
        </button>
      )}
      {mark}
    </div>
  );
});

function CopyIcon() {
  return (
    <svg viewBox="0 0 14 14" width="12" height="12" aria-hidden="true">
      <rect x="4.5" y="4.5" width="8" height="8" rx="1.5" fill="none" stroke="currentColor" />
      <path
        d="M9.5 4.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2"
        fill="none"
        stroke="currentColor"
      />
    </svg>
  );
}
