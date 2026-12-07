import { useMemo, useSyncExternalStore } from 'react';
import { HtmlPreview } from './HtmlPreview';
import type { QuoteTarget } from './QuoteSelection';
import { prepareBriefHtml, type BriefTheme } from './briefHtml';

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
 * Renders a self-contained HTML brief inline inside a strictly sandboxed,
 * scriptless `river-pilot-page:` frame with active light/dark theme syncing,
 * base `go/notes` token fallbacks, and River Pilot's native link routing and
 * selection quoting.
 */
export function RichHtmlBrief({
  html,
  title,
  openDocument,
  quoteTarget,
}: {
  html: string;
  title: string;
  openDocument?(path: string): void;
  quoteTarget?: QuoteTarget;
}) {
  const theme = useDocumentTheme();
  const prepared = useMemo(() => prepareBriefHtml(html, theme), [html, theme]);

  return (
    <HtmlPreview
      html={prepared}
      name={title}
      host={null}
      openDocument={openDocument}
      quoteTarget={quoteTarget}
      allowScripts={false}
      pageReplies={false}
      pageStateEnabled={false}
    />
  );
}
