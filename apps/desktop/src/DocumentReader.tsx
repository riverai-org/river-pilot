import { memo, useLayoutEffect, useRef } from 'react';
import { isHtmlBrief } from './briefHtml';
import { copyShownRichText, CopyIcon, SaveIcon } from './contentActions';
import { ContentContextMenu, type ContentContextMenuHandle } from './ContentContextMenu';
import { DocumentReaderLayout } from './DocumentOutline';
import { hostName, hostOf, hostOffline, useHosts } from './hosts';
import { useKeptScroll } from './keptScroll';
import { Markdown } from './Markdown';
import { DocumentQuote, quoteInMessage, type QuoteTarget } from './QuoteSelection';
import { saveReaderAsBrief, useReaderDocument, useReaderSaving } from './readerStore';
import { copyRichSelection, elementRichHtml, markdownToRichHtml } from './richCopy';
import { ThreadReference } from './ThreadReference';
import { Timestamp } from './Timestamp';

/**
 * Full-width unified Document Reader tab for any long or structured chat / peer reply.
 * Shares the exact typography, full-width breakout tables, and auto-outline rail used by
 * Briefs, Plans, and Markdown file previews.
 */
export const DocumentReader = memo(function DocumentReader({
  threadId,
  itemId,
  fallbackTitle,
  recipientId,
  at,
  openDocument,
  onBackToChat,
  canSaveBrief = false,
  ownerHost,
  quoteTarget,
}: {
  threadId: string;
  itemId: string;
  fallbackTitle: string;
  recipientId?: string;
  at?: string;
  openDocument(path: string): void;
  onBackToChat?(): void;
  canSaveBrief?: boolean;
  ownerHost?: string;
  quoteTarget?: QuoteTarget;
}) {
  const doc = useReaderDocument(threadId, itemId);
  const saving = useReaderSaving(threadId, itemId);
  const hosts = useHosts();
  const scroller = useRef<HTMLDivElement>(null);
  const scrollerRef = useKeptScroll(scroller, `river-pilot-reader-scroll-${threadId}-${itemId}`);
  const contentMenu = useRef<ContentContextMenuHandle>(null);
  const copyButton = useRef<HTMLButtonElement>(null);
  const docTextRef = useRef(doc?.text ?? '');
  useLayoutEffect(() => {
    docTextRef.current = doc?.text ?? '';
  }, [doc?.text]);

  if (!doc) {
    return (
      <div className="document-body muted">
        <p>This reply is no longer loaded in memory. Reopen it from the conversation.</p>
        {onBackToChat && (
          <p>
            <button type="button" onClick={onBackToChat}>
              Back to chat
            </button>
          </p>
        )}
      </div>
    );
  }

  const shownRecipient = doc.recipientId ?? recipientId;
  const shownAt = doc.at ?? at;
  const hostRef = ownerHost || doc.host ? { host: ownerHost ?? doc.host! } : undefined;
  const ownerLink = hostRef ? hostOf(hostRef, hosts) : null;
  const unavailableReason =
    hostRef && hostOffline(ownerLink)
      ? `${hostName(hostRef, hosts)} is offline`
      : hostRef && hosts.self.id && hostRef.host !== hosts.self.id && !ownerLink
        ? 'The owning computer is not linked'
        : !doc.text.trim()
          ? 'Nothing to save'
          : isHtmlBrief(doc.text)
            ? 'Replies starting with raw HTML cannot be saved as a Markdown brief'
            : undefined;

  const copyReply = (anchor: HTMLElement | null = copyButton.current) => {
    const text = docTextRef.current;
    if (!text.trim()) return;
    const body = scroller.current?.querySelector('.markdown');
    const html = body ? elementRichHtml(body) : markdownToRichHtml(text);
    copyShownRichText(text, html, anchor);
  };

  return (
    <section className="reader-pane" aria-label={doc.title || fallbackTitle}>
      <header className="reader-header" data-find-skip="">
        <div className="reader-header-meta">
          <strong className="reader-header-title" title={doc.title || fallbackTitle}>
            {doc.title || fallbackTitle}
          </strong>
          {shownRecipient && (
            <span className="reader-header-recipient">
              <span aria-hidden="true">→</span>
              <ThreadReference id={shownRecipient} />
            </span>
          )}
          {shownAt && (
            <span className="reader-header-time">
              <Timestamp at={shownAt} format="datetime" />
            </span>
          )}
        </div>
        <div className="reader-header-actions">
          {canSaveBrief && (
            <button
              type="button"
              className="reader-action"
              disabled={saving || Boolean(unavailableReason)}
              aria-busy={saving || undefined}
              title={unavailableReason ?? 'Save reply as a brief'}
              onClick={() => !unavailableReason && saveReaderAsBrief(doc, fallbackTitle)}
            >
              <SaveIcon size={13} />
              <span>{saving ? 'Saving…' : 'Save as Brief'}</span>
            </button>
          )}
          <button
            ref={copyButton}
            type="button"
            className="reader-action"
            aria-label="Copy document"
            title="Copy Markdown"
            onClick={() => copyReply()}
          >
            <CopyIcon size={13} />
            <span>Copy</span>
          </button>
          {onBackToChat && (
            <button
              type="button"
              className="reader-action"
              onClick={onBackToChat}
              title="Return to conversation"
            >
              Chat
            </button>
          )}
        </div>
      </header>
      <DocumentReaderLayout scroller={scroller} contentKey={`${doc.itemId}:${doc.text.length}`}>
        <div
          className="document-body reader-preview"
          ref={scrollerRef}
          tabIndex={0}
          onCopy={copyRichSelection}
          onContextMenu={(event) => contentMenu.current?.handleContextMenu(event)}
        >
          <div className="markdown">
            <Markdown
              text={doc.text}
              at={doc.at}
              cwd={doc.cwd}
              host={doc.host}
              threadId={doc.threadId}
              repoUrl={doc.repoUrl}
              repositories={doc.repositories}
              prs={doc.prs}
              listed={doc.listed}
              openDocument={openDocument}
            />
          </div>
        </div>
      </DocumentReaderLayout>
      <DocumentQuote scroller={scroller} target={quoteTarget} />
      <ContentContextMenu
        ref={contentMenu}
        scroller={scroller}
        quote={quoteTarget ? (text) => quoteInMessage(quoteTarget.threadId, text) : undefined}
        quoteDisabled={quoteTarget?.locked ?? true}
        documentCopy={doc.text.trim() ? { label: 'Copy document', copy: copyReply } : undefined}
        label="Document actions"
      />
    </section>
  );
});
