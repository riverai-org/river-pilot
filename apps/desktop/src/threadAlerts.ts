import { isBlankReply } from './transcriptView';
import type { Item } from './types';

/** Whether `item` is an undismissed system alert. */
export function isOpenAlert(item: Item): boolean {
  return item.kind === 'system' && item.state !== 'resolved';
}

/**
 * Open system alerts for `threadId`, oldest first, combining loaded transcript
 * items and open control items. A resolved copy in either source wins so a
 * just-dismissed alert never lingers.
 */
export function openThreadAlerts(
  threadId: string,
  historyItems: readonly Item[],
  controlItems: readonly Item[],
): Item[] {
  const byId = new Map<string, Item>();
  for (const item of controlItems) {
    if (item.threadId === threadId && item.kind === 'system') byId.set(item.id, item);
  }
  for (const item of historyItems) {
    if (item.threadId !== threadId || item.kind !== 'system') continue;
    const existing = byId.get(item.id);
    if (!existing || item.state === 'resolved') byId.set(item.id, item);
  }
  return [...byId.values()]
    .filter(isOpenAlert)
    .sort((a, b) => (a.seq ?? Infinity) - (b.seq ?? Infinity));
}

/**
 * ID of the last ordinary item in `items` (skipping `welcome`, resolved system
 * alerts, and docked pending questions or approvals), or `undefined` when
 * pending user sends follow the loaded transcript. Used to decide whether a
 * lone open alert is already sitting at the bottom of the transcript.
 */
export function lastVisibleTranscriptItemId(
  items: readonly Item[],
  pendingCount: number,
): string | undefined {
  if (pendingCount > 0) return undefined;
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item.id === 'welcome' || isBlankReply(item)) continue;
    if (item.kind === 'system' && item.state === 'resolved') continue;
    if ((item.kind === 'approval' || item.kind === 'question') && item.state === 'pending')
      continue;
    return item.id;
  }
  return undefined;
}

/**
 * Whether the top alert banner should show for a thread. Avoids duplicating
 * the inline `.message.system` card when the sole open alert is already the
 * bottom item of the loaded transcript, and avoids flashing while a cold
 * single-alert thread is still loading its first page.
 */
export function shouldShowAlertBanner({
  openAlerts,
  historyLoaded,
  restoring,
  turnsShown,
  lastVisibleItemId,
}: {
  openAlerts: readonly Item[];
  historyLoaded: boolean;
  restoring: boolean;
  turnsShown: boolean;
  lastVisibleItemId: string | undefined;
}): boolean {
  if (openAlerts.length === 0) return false;
  if (openAlerts.length > 1) return true;
  if (!historyLoaded || restoring || turnsShown) return false;
  return lastVisibleItemId !== openAlerts[0].id;
}

/** Compact single-line summary of an alert's text for the top strip. */
export function alertSummary(text: string): string {
  const collapsed = text.replace(/\s+/g, ' ').trim();
  return collapsed || 'Undismissed alert';
}
