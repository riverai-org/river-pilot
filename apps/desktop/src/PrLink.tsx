import {
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import { isContextMenuOnSpanningLinkSelection } from './contextMenuGuard';
import { OpenBrowserTab } from './hooks';
import {
  copyLinkUrl,
  externalBrowserClickLabel,
  isExternalBrowserClick,
  openPullRequestClick,
  shouldIgnoreLinkClick,
} from './linkActions';
import { KeyConfig } from './keys';
import { ChatTextDirection } from './chatTypography';
import { LinkContextMenu } from './LinkContextMenu';
import { ExternalBrowserIcon } from './LinkHoverBar';
import { placeAbove } from './placement';
import { report } from './report';
import { prMergeTokens } from './prMergeTokens';
import { refreshPrPreview, usePrPreview, watchPrPreview, type PrPreview } from './prPreviews';
import { pullRequestStatus } from './ThreadPullRequests';
import { THREAD_TOOLTIP_DELAY_MS } from './ThreadTooltip';
import type { PullRequest } from './types';
import { supportsInternalBrowser } from './workspace';

/**
 * A link to a pull request. A dot after its text shows the PR's status in the colors of the
 * sidebar's PR icon, and hovering or focusing it shows the PR's title, status and branches.
 * Where its text does not name the PR's repository, its accessible name adds `owner/repo#N`.
 */
export function PrLink({
  url,
  href,
  text,
  threadId,
  open,
  children,
}: {
  /** The PR's canonical URL. */
  url: string;
  href: string;
  /** The link's text as shown. */
  text: string;
  threadId?: string;
  open(href: string, options?: { externalBrowser?: boolean }): void;
  children?: ReactNode;
}) {
  const [, owner, repository, , number] = new URL(url).pathname.split('/');
  // The repository's name as a whole word of the text, as in `repo#N` or `owner/repo #N`.
  const unnamed = !new RegExp(
    `(?<![\\p{L}\\p{N}_-])${repository.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![\\p{L}\\p{N}_-])`,
    'iu',
  ).test(text);
  const anchor = useRef<HTMLAnchorElement>(null);
  const config = useContext(KeyConfig);
  const openBrowserTab = useContext(OpenBrowserTab);
  const prDefaultBrowser = config.prLinks?.defaultBrowser === true;
  const openInApp =
    Boolean(openBrowserTab) &&
    supportsInternalBrowser() &&
    config.webLinks?.defaultBrowser !== true;
  const id = useId();
  const preview = usePrPreview(url);
  /** The card is on its way or shown. */
  const [active, setActive] = useState(false);
  const [shown, setShown] = useState<Element | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; label?: string }>();
  const delay = useRef<ReturnType<typeof setTimeout>>(undefined);
  /** The pointer is on the link or its card. */
  const pointer = useRef(false);
  const focused = useRef(false);
  useEffect(() => watchPrPreview(url, anchor.current!), [url]);
  useEffect(() => () => clearTimeout(delay.current), []);
  // Escape, a click, or leaving the window dismisses the card, and cancels one still on its way.
  useEffect(() => {
    if (!active) return;
    const hide = (event: Event) => {
      if (event instanceof KeyboardEvent && event.key !== 'Escape') return;
      if (event.type === 'pointerdown' && event.target instanceof Element)
        if (event.target.closest('.pr-preview')) return;
      clearTimeout(delay.current);
      setActive(false);
      setShown(null);
    };
    window.addEventListener('keydown', hide, true);
    window.addEventListener('pointerdown', hide, true);
    window.addEventListener('blur', hide);
    return () => {
      window.removeEventListener('keydown', hide, true);
      window.removeEventListener('pointerdown', hide, true);
      window.removeEventListener('blur', hide);
    };
  }, [active]);
  const hide = () => {
    clearTimeout(delay.current);
    setActive(false);
    setShown(null);
  };
  const show = () => {
    clearTimeout(delay.current);
    if (shown) return;
    refreshPrPreview(url);
    setActive(true);
    delay.current = setTimeout(
      () => setShown(anchor.current?.closest('dialog[open]') ?? document.body),
      THREAD_TOOLTIP_DELAY_MS,
    );
  };
  // A shown card outlasts the pointer briefly, so the pointer can cross onto it and stay to read.
  const settle = () => {
    clearTimeout(delay.current);
    if (pointer.current || focused.current) return;
    if (shown) delay.current = setTimeout(hide, THREAD_TOOLTIP_DELAY_MS);
    else hide();
  };
  const enter = () => {
    pointer.current = true;
    show();
  };
  const leave = () => {
    pointer.current = false;
    settle();
  };
  const status = preview.pr && observedStatus(preview);
  const direction = useContext(ChatTextDirection);
  return (
    <>
      <a
        ref={anchor}
        dir={direction !== 'ltr' ? 'ltr' : undefined}
        href={href}
        draggable={false}
        className="pr-reference"
        aria-describedby={shown ? id : undefined}
        aria-label={unnamed ? `${text} (${owner}/${repository}#${number})` : undefined}
        onMouseEnter={enter}
        onMouseLeave={leave}
        onFocus={() => {
          focused.current = true;
          show();
        }}
        onBlur={() => {
          focused.current = false;
          settle();
        }}
        onClick={(event) => {
          event.preventDefault();
          if (shouldIgnoreLinkClick(event.nativeEvent)) return;
          hide();
          if (event.altKey) {
            void copyLinkUrl(url, anchor.current).catch((err) => void report(err, threadId));
            return;
          }
          if (openPullRequestClick(href, threadId, event.nativeEvent, prDefaultBrowser)) return;
          open(href, { externalBrowser: isExternalBrowserClick(event.nativeEvent) });
        }}
        onContextMenu={(event) => {
          if (isContextMenuOnSpanningLinkSelection(event.currentTarget, event)) return;
          event.preventDefault();
          hide();
          setMenu({
            x: event.clientX,
            y: event.clientY,
            label: event.currentTarget.textContent?.trim() || undefined,
          });
        }}
      >
        {children}
        <span
          className={`pr-reference-dot ${status?.tone ?? 'unknown'}${status?.stale ? ' stale' : ''}`}
          aria-hidden="true"
        />
      </a>
      {menu && (
        <LinkContextMenu
          x={menu.x}
          y={menu.y}
          anchor={anchor}
          target={{
            kind: 'pr',
            url,
            label: menu.label,
            threadId,
          }}
          onClose={() => setMenu(undefined)}
        />
      )}
      {shown &&
        // Outside the message, so its text never joins the message's when it is selected or copied.
        createPortal(
          <PrPreviewCard
            id={id}
            anchor={anchor}
            url={url}
            threadId={threadId}
            preview={preview}
            openInApp={openInApp}
            open={open}
            enter={enter}
            leave={leave}
            onHide={hide}
          />,
          shown,
        )}
    </>
  );
}

/**
 * The PR's status as of its latest read. A link on screen is read again every minute, so the
 * status is stale only when that read failed, returned an older observation, or has not
 * succeeded in time (`PrPreview.stale`).
 */
function observedStatus({ pr, stale }: PrPreview) {
  return pullRequestStatus(pr!, Date.parse(pr!.lastCheckedAt), stale);
}

function PrPreviewCard({
  id,
  anchor,
  url,
  threadId,
  preview,
  openInApp,
  open,
  enter,
  leave,
  onHide,
}: {
  id: string;
  anchor: RefObject<HTMLAnchorElement | null>;
  url: string;
  threadId?: string;
  preview: PrPreview;
  openInApp: boolean;
  open(href: string, options?: { externalBrowser?: boolean }): void;
  enter(): void;
  leave(): void;
  onHide(): void;
}) {
  const card = useRef<HTMLDivElement>(null);
  const [copied, setCopied] = useState(false);
  const copiedTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(copiedTimer.current), []);
  useLayoutEffect(() => card.current!.showPopover(), []);
  // The card grows as the PR's details arrive, so it is placed again after every render.
  useLayoutEffect(() => placeAbove(card.current!, anchor.current!.getBoundingClientRect()));
  // It follows its link as the chat scrolls, as the instant tooltip does.
  useEffect(() => {
    const place = () => placeAbove(card.current!, anchor.current!.getBoundingClientRect());
    window.addEventListener('scroll', place, true);
    window.addEventListener('resize', place);
    return () => {
      window.removeEventListener('scroll', place, true);
      window.removeEventListener('resize', place);
    };
  }, [anchor]);
  const { pr, error, note } = preview;
  const [, owner, repo, , number] = new URL(url).pathname.split('/');
  const status = pr && observedStatus(preview);
  const details =
    pr?.state === 'OPEN'
      ? prMergeTokens(pr)
          .filter((token) => !['draft', 'error'].includes(token.kind))
          .map((token) => token.label)
          .join(' · ')
      : '';
  return (
    <div
      ref={card}
      id={id}
      className="thread-tooltip pr-preview"
      role="tooltip"
      popover="manual"
      onMouseEnter={enter}
      onMouseLeave={leave}
    >
      <div className="pr-preview-header">
        <div className="pr-preview-label">
          {owner}/{repo}#{number}
        </div>
        <span className="pr-preview-actions">
          <button
            type="button"
            className="link-hover-action"
            aria-label="Copy PR URL"
            title={copied ? 'Copied' : 'Copy PR URL'}
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              void copyLinkUrl(url, null).then(
                () => {
                  setCopied(true);
                  clearTimeout(copiedTimer.current);
                  copiedTimer.current = setTimeout(() => setCopied(false), 1200);
                },
                (err) => void report(err, threadId),
              );
            }}
          >
            {copied ? (
              <svg
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.6"
                aria-hidden="true"
              >
                <path d="M3.5 8.5 6.5 11.5 12.5 4.5" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
            ) : (
              <svg
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                aria-hidden="true"
              >
                <rect x="5" y="5" width="8" height="8" rx="1.5" />
                <path d="M3 11V3.5A1.5 1.5 0 0 1 4.5 2H11" strokeLinecap="round" />
              </svg>
            )}
          </button>
          <button
            type="button"
            className="link-hover-action"
            aria-label={openInApp ? 'Open in River Pilot' : 'Open in default browser'}
            title={
              openInApp
                ? `Open in River Pilot (${externalBrowserClickLabel()} for browser)`
                : 'Open in default browser'
            }
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              onHide();
              open(url, { externalBrowser: isExternalBrowserClick(event.nativeEvent) });
            }}
          >
            <ExternalBrowserIcon />
          </button>
        </span>
      </div>
      {pr && status ? (
        <>
          <strong>{pr.title}</strong>
          <div className="thread-tooltip-status">
            <span className={`pr-reference-dot ${status.tone}`} aria-hidden="true" />
            {stateLabel(pr, status.label, status.stale)}
          </div>
          {details && <div>{details}</div>}
          <div className="pr-preview-branches">
            {pr.headRefName} → {pr.baseRefName}
          </div>
        </>
      ) : (
        !error && <div>Reading the pull request…</div>
      )}
      {note && <div>{note}</div>}
      {error && (
        <div>
          {pr ? 'Could not refresh this pull request' : 'Could not read this pull request'}: {error}
        </div>
      )}
    </div>
  );
}

function stateLabel(pr: PullRequest, label: string, stale: boolean) {
  if (pr.state === 'MERGED' && pr.mergedAt)
    return `Merged ${new Date(pr.mergedAt).toLocaleDateString(undefined, { dateStyle: 'medium' })}`;
  return pr.state === 'OPEN' && !pr.isDraft && !stale ? `Open · ${label}` : label;
}
