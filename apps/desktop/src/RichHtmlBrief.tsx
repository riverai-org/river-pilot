import { useMemo, useSyncExternalStore } from 'react';
import { HtmlPreview } from './HtmlPreview';
import type { QuoteTarget } from './QuoteSelection';
import { currentDocumentTheme, prepareBriefHtml, type BriefTheme } from './briefHtml';
import { briefPagePath } from './pageBridge';
import type { NeedsHuman } from './types';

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
  scrollKey,
  html,
  title,
  host = null,
  openDocument,
  quoteTarget,
  replyTarget,
  pageReplies = false,
  needsHuman,
  toolbar,
}: {
  /** Persisted brief artifact ID; absent on unsaved drafts (keeps replies & state off). */
  briefId?: string;
  /** Where the brief's scroll position is kept (`keptScroll.ts`). */
  scrollKey?: string;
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
  /** Needs-you decision cards for two-way linking with inline `<section data-rp-questions>` cards. */
  needsHuman?: NeedsHuman[];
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
      scrollKey={scrollKey}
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
      needsHuman={needsHuman}
      toolbar={toolbar}
    />
  );
}
