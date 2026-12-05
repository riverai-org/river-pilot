import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { type CloseHooks, closeSender } from '../src/closes';
import { LinkError } from '../src/linkError';

/**
 * A close whose calls answer when `answer` or `refuse` is called. Any hook
 * this harness does not name is logged by name, so a new cue shows up here.
 */
function harness() {
  const log: string[] = [];
  let answer: () => void = () => {};
  let refuse: (error: unknown) => void = () => {};
  const hooks: Partial<CloseHooks> = {
    send: () => {
      log.push('send');
      return new Promise((resolve, reject) => {
        answer = () => resolve(undefined);
        refuse = reject;
      });
    },
    refused: (error) => log.push(`refused: ${String(error)}`),
    settled: () => log.push('settled'),
  };
  closeSender(
    new Proxy(hooks, {
      get: (target, name: string) => target[name as keyof CloseHooks] ?? (() => log.push(name)),
    }) as CloseHooks,
    Promise.resolve(),
  );
  return { log, answer: () => answer(), refuse: (error: unknown) => refuse(error) };
}

const drop = () => new LinkError('the link to vm closed');
/**
 * What a host answers a call that failed inside it partway, as one whose
 * handler panicked does (`link::serve::may_have_run`): it may have run.
 */
const failedPartway = (call: string) =>
  `${call} failed inside the daemon and may have run in part; treat it as a call that may have run before the link dropped`;
const TEN_MINUTES = 10 * 60_000;

describe('a close over a link that may drop', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('says nothing about a close unanswered past ten minutes, and keeps it hidden', async () => {
    const close = harness();
    await vi.advanceTimersByTimeAsync(TEN_MINUTES + 1_000);
    expect(close.log, 'no note while the close is out').toEqual(['send']);
    close.answer();
    await vi.advanceTimersByTimeAsync(0);
    expect(close.log).toEqual(['send', 'settled']);
  });

  it('keeps sending a close past ten minutes through dropped links, silently', async () => {
    const close = harness();
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    close.refuse(drop());
    await vi.advanceTimersByTimeAsync(1_000);
    close.refuse(drop());
    await vi.advanceTimersByTimeAsync(2_000);
    expect(close.log).toEqual(['send', 'send', 'send']);
  });

  it('sends a close its host answers may have run again only after its backoff, never at once', async () => {
    const close = harness();
    await vi.advanceTimersByTimeAsync(0);
    close.refuse(failedPartway('act'));
    await vi.advanceTimersByTimeAsync(999);
    expect(close.log, 'sent again before its backoff').toEqual(['send']);
    await vi.advanceTimersByTimeAsync(1);
    expect(close.log).toEqual(['send', 'send']);
    // A handler that fails every time: a minute of refusals is a few
    // sends, the backoff doubling up to 15 s.
    for (let second = 0; second < 60; second++) {
      close.refuse(failedPartway('act'));
      await vi.advanceTimersByTimeAsync(1_000);
    }
    const sends = close.log.filter((entry) => entry === 'send').length;
    expect(sends).toBeLessThanOrEqual(8);
    expect(close.log.every((entry) => entry === 'send')).toBe(true);
  });

  it('brings the row back with a refusal', async () => {
    const close = harness();
    await vi.advanceTimersByTimeAsync(0);
    close.refuse(new Error('Only unused threads can be closed.'));
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    expect(close.log).toEqual([
      'send',
      'settled',
      'refused: Error: Only unused threads can be closed.',
    ]);
  });
});
