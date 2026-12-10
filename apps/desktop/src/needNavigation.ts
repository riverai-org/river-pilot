import type { Item, NeedsHuman } from './types';

export type NeedTarget =
  { kind: 'url'; url: string } | { kind: 'thread'; threadId: string; itemId?: string };

/** The thread a `thread:<id>` link names, without the `?…` a declaring feature may add. */
export function linkedThread(url: string): string | undefined {
  return url.startsWith('thread:') ? url.slice('thread:'.length).split('?')[0] : undefined;
}

export function needTarget(
  need: Pick<NeedsHuman, 'kind' | 'url' | 'threadId' | 'itemId'>,
): NeedTarget {
  if (need.kind === 'question' || need.kind === 'approval' || !need.url)
    return { kind: 'thread', threadId: need.threadId, itemId: need.itemId };
  const threadId = linkedThread(need.url);
  if (threadId !== undefined) {
    if (!threadId) throw new Error('Thread link is missing its thread ID');
    return { kind: 'thread', threadId };
  }
  if (!URL.canParse(need.url)) throw new Error('Unsupported pull request link');
  const url = new URL(need.url);
  if (url.protocol !== 'https:' || url.username || url.password)
    throw new Error(
      url.username || url.password
        ? 'Unsupported pull request link (credentials are not allowed)'
        : `Unsupported pull request link (${url.protocol})`,
    );
  return { kind: 'url', url: url.href };
}

export function declaredNeedId(
  threadId: string,
  need: { kind: 'decision' | 'pr_approval' | 'action'; url: string; title: string },
): string {
  return `${need.kind}:${threadId}:${need.url}:${need.title}`;
}

export function latestHumanItem(items: Item[]): Item | undefined {
  return (
    items.findLast((item) => item.kind === 'question' && item.state === 'pending') ??
    items.findLast((item) => item.kind === 'assistant' && (item.reply || item.notification))
  );
}

/** What a click on a desktop notification opens, as the core names it. */
export interface NotificationTarget {
  threadId: string;
  /** The message, reply, question, or approval the notification is about. */
  itemId?: string;
}

/**
 * Where a clicked notification goes: its item, or the question of a
 * decision that item declared, opened as that decision's Needs-you card
 * would open it, so the question shows unfolded.
 */
export function notificationDestination(
  target: NotificationTarget,
  needs: readonly NeedsHuman[],
): { threadId: string; itemId?: string; needId?: string } {
  const { threadId, itemId } = target;
  if (!itemId) return { threadId };
  const need = needs.find(
    (need) =>
      !need.dismissed &&
      need.threadId === threadId &&
      need.itemId === itemId &&
      need.question?.state === 'pending',
  );
  return need?.question
    ? { threadId, itemId: need.question.id, needId: need.id }
    : { threadId, itemId };
}

/**
 * Hands each clicked notification's target, or each opened `river-pilot://`
 * link, to `opened`. The host keeps one until it is taken, so the first
 * take waits for the listener: one between an earlier take and the
 * registration would otherwise announce itself to nobody and stay unopened.
 */
export function followNotificationClicks<T = NotificationTarget>(
  listen: (announced: () => void) => Promise<() => void>,
  take: () => Promise<T | null>,
  opened: (target: T) => void,
  fail: (error: unknown) => void,
): () => void {
  const pull = () =>
    void take()
      .then((target) => target && opened(target))
      .catch(fail);
  const stop = listen(pull);
  void stop.then(pull).catch(fail);
  return () => void stop.then((unlisten) => unlisten()).catch(() => {});
}
