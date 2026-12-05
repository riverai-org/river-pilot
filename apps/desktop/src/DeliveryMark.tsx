import { useEffect, useState } from 'react';
import type { PendingSend } from './outbox';
import type { Item } from './types';

/**
 * How far one of the user's messages has got. `sending`: the host has not
 * accepted it yet; `received`: the host's daemon accepted it and stored it;
 * `read`: the agent has worked or replied since, so the message was in what
 * it read.
 */
export type Receipt = 'sending' | 'received' | 'read';

/**
 * The messages the agent has read: every one of the user's with reasoning, a
 * tool call or a reply after it in the transcript.
 */
export function readMessages(items: readonly Item[]): ReadonlySet<string> {
  const last = items.findLastIndex(
    (item) => item.kind === 'assistant' || item.kind === 'reasoning' || item.kind === 'tool',
  );
  return new Set(
    items
      .slice(0, Math.max(last, 0))
      .filter((item) => item.kind === 'user')
      .map((item) => item.id),
  );
}

/** How long a message may wait for the host before the mark shows it is still sending. */
export const SLOW_SEND_MS = 1500;

/**
 * The receipt for a message still in the outbox: received once the outbox
 * reports the host's answer or the host's queue lists it, whichever comes
 * first; none once delivery failed.
 */
export function sendReceipt(send: PendingSend, hostQueued: boolean): Receipt | undefined {
  if (send.state === 'failed') return undefined;
  return send.state === 'delivered' || hostQueued ? 'received' : 'sending';
}

/** A small mark under the user's bubble: nothing, ✓ once the host has stored it, ✓✓ once the agent has read it. */
export function DeliveryMark({ receipt, sentAt }: { receipt?: Receipt; sentAt?: string }) {
  const slow = useSlow(receipt === 'sending', sentAt);
  if (!receipt) return null;
  if (receipt === 'sending')
    return (
      <span
        className="delivery-mark"
        data-receipt="sending"
        data-slow={slow || undefined}
        role="img"
        aria-label="Sending"
        title={slow ? 'Sending' : undefined}
      >
        {slow && <span className="delivery-spinner" />}
      </span>
    );
  const label = receipt === 'read' ? 'Read by the agent' : 'Received by the host';
  return (
    <span
      className="delivery-mark"
      data-receipt={receipt}
      role="img"
      aria-label={label}
      title={label}
    >
      <svg viewBox="0 0 16 10" width="14" height="9" aria-hidden="true">
        <path d="M1 5.5 4 8.5 10 1.5" />
        {receipt === 'read' && <path d="M8.5 8.5 14.5 1.5" />}
      </svg>
    </span>
  );
}

/** Whether a message still sending was sent more than `SLOW_SEND_MS` ago. */
function useSlow(sending: boolean, sentAt?: string) {
  const [since] = useState(() => {
    const at = sentAt ? Date.parse(sentAt) : NaN;
    return Number.isFinite(at) ? Math.min(at, Date.now()) : Date.now();
  });
  const [slow, setSlow] = useState(() => Date.now() - since >= SLOW_SEND_MS);
  useEffect(() => {
    if (!sending || slow) return;
    const timer = setTimeout(() => setSlow(true), since + SLOW_SEND_MS - Date.now());
    return () => clearTimeout(timer);
  }, [sending, slow, since]);
  return sending && slow;
}
