import { useMemo, useSyncExternalStore } from 'react';
import { HtmlPreview } from './HtmlPreview';
import type { QuoteTarget } from './QuoteSelection';
import { prepareBriefHtml, type BriefTheme } from './briefHtml';
import { briefPagePath } from './pageBridge';

function currentDocumentTheme(): BriefTheme {
  return document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
}

function subscribeDocumentTheme(onStoreChange: () => void): () => void {
  const observer = new MutationObserver(onStoreChange);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['data-theme'],
  });
  return () => observer.disconnect();
}

/** Tracks River Pilot's active light/dark mode from `<html data-theme>`. */
export function useDocumentTheme(): BriefTheme {
  return useSyncExternalStore(
    subscribeDocumentTheme,
    currentDocumentTheme,
    (): BriefTheme => 'light',
  );
}

export type RichHtmlBriefView = 'rendered' | 'source';

/**
 * Header switch for Rich HTML briefs: toggles between the rendered inline HTML
 * report and raw HTML source inspection/editing.
 */
export function RichHtmlBriefViewSwitch({
  view,
  onChange,
}: {
  view: RichHtmlBriefView;
  onChange(view: RichHtmlBriefView): void;
}) {
  return (
    <div className="document-view-switch" role="group" aria-label="Brief view">
      <button
        type="button"
        title="Read the rendered HTML brief"
        aria-pressed={view === 'rendered'}
        onClick={() => onChange('rendered')}
      >
        Rendered
      </button>
      <button
        type="button"
        title="Inspect or edit the HTML source"
        aria-pressed={view === 'source'}
        onClick={() => onChange('source')}
      >
        Source
      </button>
    </div>
  );
}

/**
 * Renders a self-contained HTML brief inline inside an opaque-origin,
 * zero-network `river-pilot-page:` frame (`sandbox="allow-scripts"`, never
 * `allow-same-origin`, with workspace image reads blocked) with active
 * light/dark theme syncing, base `go/notes` + native decision-card styles,
 * River Pilot's native link routing and selection quoting, per-brief
 * persistent `pageState`, and opt-in gesture-gated `Send / Ignore / Explain`
 * replies routed to the brief's owning thread.
 */
export function RichHtmlBrief({
  briefId,
  html,
  title,
  host = null,
  openDocument,
  quoteTarget,
  replyTarget,
  pageReplies = false,
  toolbar,
}: {
  /** Persisted brief artifact ID; absent on unsaved drafts (keeps replies & state off). */
  briefId?: string;
  html: string;
  title: string;
  /** The owning thread's host (`null` for this machine). */
  host?: string | null;
  openDocument?(path: string): void;
  quoteTarget?: QuoteTarget;
  /** The brief's owning thread, which receives inline brief actions and scopes `pageState`. */
  replyTarget?: QuoteTarget;
  /** Opt-in (`config.pageReplies`) enabling gesture-gated replies from this brief. */
  pageReplies?: boolean;
  /** Action row target where the brief's reply-permission toggle icon portals once answered. */
  toolbar?: HTMLElement | null;
}) {
  const theme = useDocumentTheme();
  const briefPath = briefId ? briefPagePath(briefId) : undefined;
  const hasPersistedBrief = Boolean(briefPath);
  const repliesActive = Boolean(hasPersistedBrief && pageReplies);
  const prepared = useMemo(
    () => prepareBriefHtml(html, theme, { replies: repliesActive, storage: hasPersistedBrief }),
    [html, theme, repliesActive, hasPersistedBrief],
  );

  return (
    <HtmlPreview
      html={prepared}
      name={title}
      path={briefPath}
      resolvedPath={briefPath}
      dir={undefined}
      host={host}
      openDocument={openDocument}
      quoteTarget={quoteTarget}
      replyTarget={replyTarget}
      allowImages={false}
      pageReplies={repliesActive}
      pageStateEnabled={hasPersistedBrief}
      syntheticIdentity={hasPersistedBrief}
      toolbar={toolbar}
    />
  );
}
