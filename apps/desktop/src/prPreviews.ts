import { useCallback, useSyncExternalStore } from 'react';
import { isLinkError, workflow } from './api';
import { errorText } from './report';
import type { PullRequest } from './types';

/** How long an open PR's preview stays current; a link on screen is read again after this. */
export const PR_PREVIEW_REFRESH_MS = 60_000;
/** How long a merged or closed PR's preview stays current; such a PR rarely changes. */
export const SETTLED_PR_PREVIEW_REFRESH_MS = 15 * 60_000;
/** A preview turns stale once no read has succeeded for its refresh interval and this long. */
const STALE_GRACE_MS = 60_000;
/** Previews kept for PRs no link shows any more. */
const KEPT = 500;

/** What a chat link knows about the pull request it names. */
export interface PrPreview {
  /** The latest read, with `lastCheckedAt` set to when it was read, and `error` once a later read failed. */
  pr?: PullRequest;
  /** Why the latest read failed. */
  error?: string;
  /** Why the latest read returned an older observation, such as a low GitHub quota. */
  note?: string;
  /** `pr` may be out of date: the latest read returned a cached observation or could not reach
   * the daemon, or no read has succeeded for longer than the refresh interval allows. */
  stale?: boolean;
}

interface Entry {
  url: string;
  preview: PrPreview;
  /** When the latest read finished; 0 before the first. */
  readAt: number;
  /** When the latest read that returned the PR finished; 0 before the first. */
  seenAt: number;
  reading: boolean;
  listeners: Set<() => void>;
}

const EMPTY: PrPreview = {};
const entries = new Map<string, Entry>();
/** Elements on screen that name a PR, and the PR each names. */
const onScreen = new Map<Element, string>();
const watched = new Map<Element, string>();
let observer: IntersectionObserver | undefined;
let timer: ReturnType<typeof setInterval> | undefined;

const owner = '[a-z\\d](?:[a-z\\d-]*[a-z\\d])?';
const pullPath = new RegExp(
  `^https://github\\.com/(${owner})/([\\w.-]+)/pull/([1-9]\\d*)(?:[/?#]|$)`,
  'i',
);

/** The pull request a link points at, as its canonical URL; `undefined` for any other link. */
export function pullRequestUrl(href: string | undefined): string | undefined {
  const match = href ? pullPath.exec(href) : null;
  if (!match || ['.', '..'].includes(match[2])) return;
  return `https://github.com/${match[1]}/${match[2]}/pull/${match[3]}`;
}

/** Drops the oldest previews no link shows until at most `budget` remain; shown ones stay. */
function prune(budget: number) {
  for (const [key, old] of entries) {
    if (entries.size <= budget) break;
    if (!old.listeners.size && !old.reading) entries.delete(key);
  }
}

function entry(url: string): Entry {
  const key = url.toLowerCase();
  let found = entries.get(key);
  if (found) return found;
  prune(KEPT - 1);
  found = { url, preview: EMPTY, readAt: 0, seenAt: 0, reading: false, listeners: new Set() };
  entries.set(key, found);
  return found;
}

function publish(target: Entry, preview: PrPreview) {
  target.preview = preview;
  target.listeners.forEach((notify) => notify());
}

function interval(target: Entry) {
  const settled = !target.preview.error && target.preview.pr && target.preview.pr.state !== 'OPEN';
  return settled ? SETTLED_PR_PREVIEW_REFRESH_MS : PR_PREVIEW_REFRESH_MS;
}

function due(target: Entry, now: number) {
  if (target.reading) return false;
  return !target.readAt || now - target.readAt >= interval(target);
}

/**
 * Reads `url`'s PR from the daemon unless the preview is current or a read is under way. A
 * preview whose last good read is overdue is marked stale first, even while a read waits: a call
 * to an unreachable daemon stays pending until the link returns, rather than failing.
 */
export function refreshPrPreview(url: string) {
  const target = entry(url);
  const now = Date.now();
  const { pr, stale } = target.preview;
  if (pr && !stale && now - target.seenAt >= interval(target) + STALE_GRACE_MS)
    publish(target, { ...target.preview, stale: true });
  if (!due(target, now)) return;
  target.reading = true;
  workflow<{ pr: Omit<PullRequest, 'threadId' | 'lastCheckedAt' | 'error'>; note?: string | null }>(
    '',
    'pr_preview',
    { url: target.url },
  )
    .then(
      ({ pr, note }) => {
        target.readAt = target.seenAt = Date.now();
        publish(target, {
          pr: {
            ...pr,
            threadId: '',
            lastCheckedAt: new Date(target.readAt).toISOString(),
            error: null,
          },
          note: note ?? undefined,
          stale: !!note,
        });
      },
      (error: unknown) => {
        // A dead link to the daemon is the host chip's to show: the preview keeps its last
        // observation, marked stale, and the next refresh tries again.
        if (isLinkError(error)) {
          if (target.preview.pr) publish(target, { ...target.preview, stale: true });
          return;
        }
        // A PR that cannot be read shows why in its preview; the read is tried again later.
        const text = errorText(error);
        target.readAt = Date.now();
        const last = target.preview.pr;
        publish(target, { pr: last && { ...last, error: text }, error: text });
      },
    )
    .finally(() => {
      target.reading = false;
    });
}

function refreshShown() {
  if (document.visibilityState === 'hidden') return;
  for (const url of new Set(onScreen.values())) refreshPrPreview(url);
}

function shown(element: Element, visible: boolean) {
  const url = watched.get(element);
  if (visible && url) {
    onScreen.set(element, url);
    refreshPrPreview(url);
    timer ??= setInterval(refreshShown, PR_PREVIEW_REFRESH_MS / 2);
  } else onScreen.delete(element);
  if (!onScreen.size) {
    clearInterval(timer);
    timer = undefined;
  }
}

/**
 * Keeps `url`'s preview current while `element` is on screen: it is read when the element
 * scrolls into view and again while it stays there, so links offscreen cost no reads.
 */
export function watchPrPreview(url: string, element: Element): () => void {
  if (typeof IntersectionObserver === 'undefined') return () => {};
  if (!observer) {
    observer = new IntersectionObserver((records) => {
      for (const record of records) shown(record.target, record.isIntersecting);
    });
    document.addEventListener('visibilitychange', refreshShown);
  }
  watched.set(element, url);
  observer.observe(element);
  return () => {
    observer?.unobserve(element);
    shown(element, false);
    watched.delete(element);
  };
}

/** `url`'s latest preview; empty until its first read finishes. */
export function usePrPreview(url: string): PrPreview {
  const subscribe = useCallback(
    (notify: () => void) => {
      const target = entry(url);
      target.listeners.add(notify);
      return () => {
        target.listeners.delete(notify);
        prune(KEPT);
      };
    },
    [url],
  );
  return useSyncExternalStore(
    subscribe,
    () => entries.get(url.toLowerCase())?.preview ?? EMPTY,
    () => EMPTY,
  );
}
