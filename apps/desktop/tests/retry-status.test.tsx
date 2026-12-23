// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { RetryStatus } from '../src/RetryStatus';

const now = new Date('2026-10-01T12:00:00Z');

function render(delay: number) {
  return renderToStaticMarkup(
    <RetryStatus
      retry={{
        attempt: 2,
        maxAttempts: 4,
        retryAt: new Date(now.getTime() + delay).toISOString(),
        reason: 'Provider unavailable',
      }}
    />,
  );
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('retry countdown', () => {
  it('updates the mounted countdown through its deadline and stops the timer', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <RetryStatus
            retry={{
              attempt: 2,
              maxAttempts: 4,
              retryAt: new Date(now.getTime() + 2000).toISOString(),
              reason: 'Provider unavailable',
            }}
          />,
        );
      });
      const status = container.querySelector('[role="status"]');
      expect(status?.textContent).toBe('Retrying · attempt 2 of 4 · in 2s');
      await act(async () => {
        vi.advanceTimersByTime(1000);
      });
      expect(status?.textContent).toBe('Retrying · attempt 2 of 4 · in 1s');
      await act(async () => {
        vi.advanceTimersByTime(1000);
      });
      expect(status?.textContent).toBe('Retrying · attempt 2 of 4…');
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it.each([
    [1001, 2],
    [1000, 1],
    [1, 1],
  ])('rounds %i ms of remaining backoff up to %i seconds', (delay, seconds) => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    const html = render(delay);
    expect(html).toContain(`Retrying · attempt 2 of 4 · in ${seconds}s`);
    expect(html).toContain('role="status"');
    expect(html).toContain('title="Provider unavailable"');
  });

  it('says the model service is unavailable, since when, and how to stop or switch', () => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    const html = renderToStaticMarkup(
      <RetryStatus
        retry={{
          attempt: 7,
          maxAttempts: 0,
          retryAt: new Date(now.getTime() + 40_000).toISOString(),
          reason: 'request to responses failed: error sending request',
          unreachableSince: new Date(now.getTime() - 185_000).toISOString(),
        }}
      />,
    );
    const since = new Date(now.getTime() - 185_000).toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
    expect(html).toContain(
      `Model service unavailable since ${since} · retrying in 40s · Stop to cancel or switch models`,
    );
    expect(html).not.toContain(' of ');
  });

  it('names a rate limit, when it began, and an unbounded attempt', () => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    const html = renderToStaticMarkup(
      <RetryStatus
        retry={{
          attempt: 9,
          maxAttempts: 0,
          retryAt: new Date(now.getTime() + 12_000).toISOString(),
          reason: 'rate limited, retrying in 12s: messages: HTTP 429 Too Many Requests',
          rateLimitedSince: new Date(now.getTime() - 95_000).toISOString(),
        }}
      />,
    );
    const since = new Date(now.getTime() - 95_000).toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
    expect(html).toContain(`Rate limited since ${since} · retrying · attempt 9 · in 12s`);
    expect(html).not.toContain(' of ');
  });

  it('shows a calm account-busy countdown when the provider name is known', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <RetryStatus
            retry={{
              attempt: 4,
              maxAttempts: 0,
              retryAt: new Date(now.getTime() + 5_000).toISOString(),
              reason: 'rate limited, retrying in 5s: responses: HTTP 429 Too Many Requests',
              rateLimitedSince: new Date(now.getTime() - 10_000).toISOString(),
              provider: 'Example',
              busyScope: 'account',
            }}
          />,
        );
      });
      const status = container.querySelector('[role="status"]');
      expect(status?.textContent).toBe('Example is busy for this account, retrying in 5s');
      expect(status?.getAttribute('aria-label')).toBe('Example is busy for this account, retrying');
      expect(status?.textContent).not.toContain('attempt');
      await act(async () => {
        vi.advanceTimersByTime(5_000);
      });
      expect(status?.textContent).toBe('Example is busy for this account, retrying…');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('shows a calm service-busy status when busyScope is service', () => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    const html = renderToStaticMarkup(
      <RetryStatus
        retry={{
          attempt: 3,
          maxAttempts: 0,
          retryAt: new Date(now.getTime() + 2_000).toISOString(),
          reason: 'rate limited, retrying in 2s: responses: HTTP 503 Service Unavailable',
          rateLimitedSince: new Date(now.getTime() - 4_000).toISOString(),
          provider: 'Example',
          busyScope: 'service',
        }}
      />,
    );
    expect(html).toContain('Example is busy, retrying in 2s');
    expect(html).not.toContain('for this account');
    expect(html).not.toContain('attempt');
  });

  it.each([0, -1000])('shows reconnecting without a countdown at %i ms', (delay) => {
    vi.useFakeTimers();
    vi.setSystemTime(now);
    const html = render(delay);
    expect(html).toContain('Retrying · attempt 2 of 4…');
    expect(html).not.toContain(' · in ');
    expect(html).toContain('class="shimmer"');
  });
});
