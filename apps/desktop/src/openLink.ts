import { openUrl } from '@tauri-apps/plugin-opener';
import { classifyLink } from './linkClassifier';
import { supportsInternalBrowser } from './workspace';

/** How a surface opens what its links name; a link it has no opener for does not open. */
export interface LinkOpeners {
  openDocument?(path: string): void;
  openThread?(id: string): void;
  openPlan?(reference: string): Promise<void> | void;
  openWarp?(id: string): void;
  openRiverPilotLink?(url: string): void;
  /**
   * Opens an `http(s)://` URL inside River Pilot's built-in browser tab when supported (macOS), or
   * in the default browser where Settings says so; a failure to open it rejects.
   */
  openBrowserTab?(url: string): Promise<void> | void;
  /** Forces `http(s)://` URLs to open in the OS default browser even if `openBrowserTab` is set. */
  externalBrowser?: boolean;
}

/** Opens an `http(s)://`, `mailto:`, or `tel:` link directly in the OS default browser/handler. */
export async function openExternalUrl(href: string): Promise<void> {
  const classified = classifyLink(href);
  if (classified.kind === 'web' || classified.kind === 'contact') {
    await openUrl(classified.url);
    return;
  }
  throw new Error(`Unsupported external URL: ${href}`);
}

/** What opening `href` with `openers` does, or `undefined` when they cannot open it. */
function opener(
  href: string,
  {
    openDocument,
    openThread,
    openPlan,
    openWarp,
    openRiverPilotLink,
    openBrowserTab,
    externalBrowser,
  }: LinkOpeners,
): (() => Promise<void> | void) | undefined {
  const classified = classifyLink(href);
  switch (classified.kind) {
    case 'thread':
      return openThread && (() => openThread(classified.id));
    case 'plan':
      return openPlan && (() => openPlan(classified.reference));
    case 'river-pilot':
      return openRiverPilotLink && (() => openRiverPilotLink(classified.url));
    case 'warp':
      return openWarp && (() => openWarp(classified.id));
    case 'web':
      if (!externalBrowser && openBrowserTab && supportsInternalBrowser()) {
        return () => openBrowserTab(classified.url);
      }
      return () => openUrl(classified.url);
    case 'contact':
      return () => openUrl(classified.url);
    case 'file':
      return openDocument && (() => openDocument(href));
    case 'anchor':
    case 'unsupported':
      return undefined;
  }
}

/** Whether `openLink` opens `href` with `openers`. */
export function opensLink(href: string, openers: LinkOpeners): boolean {
  return !!opener(href, openers);
}

/**
 * Opens a link according to its strict classified kind:
 * - `http(s)://` opens in River Pilot's built-in browser tab on macOS when `openBrowserTab` is provided
 *   (falling back to the OS default browser elsewhere, or when `externalBrowser` is true).
 * - `mailto:` and `tel:` open in the OS default app.
 * - `thread:`, `plan:`/`brief:`/`artifact:`, `river-pilot://`, and `warp:` navigate in-app.
 * - File paths open via `openDocument`.
 * - Same-page `#` anchors do nothing; any other link throws.
 */
export async function openLink(href: string, openers: LinkOpeners) {
  const open = opener(href, openers);
  if (open) await open();
  else if (!href.startsWith('#')) throw new Error(`Unsupported or malformed link: ${href}`);
}
