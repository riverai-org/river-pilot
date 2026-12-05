/**
 * Runs `fetch` once every subscription is live, so an event the host sends
 * between the fetch's reply and a late subscription is never lost.
 */
export function fetchWhenSubscribed(
  subscriptions: Promise<unknown>[],
  fetch: () => void,
  active: () => boolean,
) {
  void Promise.allSettled(subscriptions).then(() => {
    if (active()) fetch();
  });
}
