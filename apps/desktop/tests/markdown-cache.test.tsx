// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const jsxCalls = vi.hoisted(() => ({ count: 0 }));
vi.mock('hast-util-to-jsx-runtime', async (original) => {
  const actual = await original<typeof import('hast-util-to-jsx-runtime')>();
  return {
    ...actual,
    toJsxRuntime: (
      tree: Parameters<typeof actual.toJsxRuntime>[0],
      options: Parameters<typeof actual.toJsxRuntime>[1],
    ) => {
      jsxCalls.count += 1;
      return actual.toJsxRuntime(tree, options);
    },
  };
});

import { knownPrs, UNKNOWN_PRS, type ReferenceRepositories } from '../src/githubRepositories';
import { Markdown } from '../src/Markdown';
import {
  createChatMarkdownCache,
  estimateHastEntryBytes,
  getMarkdownCacheStats,
  MARKDOWN_CACHE_MAX_BYTES,
  MARKDOWN_CACHE_MAX_ENTRIES,
  mayContainGitHubReference,
  parseChatMarkdown,
  referenceSignature,
  resetMarkdownCacheForTest,
} from '../src/markdownCache';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  resetMarkdownCacheForTest();
  jsxCalls.count = 0;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  resetMarkdownCacheForTest();
  vi.unstubAllGlobals();
});

describe('chat Markdown HAST LRU cache and processor reuse', () => {
  it('uses bounded defaults of 512 entries and an 8 MiB byte budget', () => {
    expect(MARKDOWN_CACHE_MAX_ENTRIES).toBe(512);
    expect(MARKDOWN_CACHE_MAX_BYTES).toBe(8 * 1024 * 1024);
  });

  it('reuses compiled processors and returns cached HAST trees on repeat parses', () => {
    const cache = createChatMarkdownCache({ maxEntries: 16, maxBytes: 1024 * 1024 });
    const repoUrl = 'https://github.com/acme/widgets';
    const prs = knownPrs([`${repoUrl}/pull/12`]);
    const listed = [repoUrl];

    // Base messages without references share prebuilt processors (0 dynamic processor builds).
    const plainFirst = cache.parse('Hello **world**.', { repoUrl, prs, listed });
    const plainSecond = cache.parse('Hello **world**.', { repoUrl, prs, listed });
    expect(plainSecond).toBe(plainFirst);
    expect(cache.stats()).toMatchObject({
      entries: 1,
      hits: 1,
      misses: 1,
      processors: 0,
      processorBuilds: 0,
    });

    // Reference-bearing messages sharing the same option shape reuse one compiled processor.
    const refA = cache.parse('Check #12 next.', { repoUrl, prs, listed });
    const refB = cache.parse('Also see #13.', { repoUrl, prs, listed });
    const refAAgain = cache.parse('Check #12 next.', { repoUrl, prs, listed });
    expect(refAAgain).toBe(refA);
    expect(refB).not.toBe(refA);
    expect(cache.stats()).toMatchObject({
      entries: 3,
      hits: 2,
      misses: 3,
      processors: 1,
      processorBuilds: 1,
    });

    // Distinct `breaks` option builds a separate processor once and caches separately.
    const withBreaks = cache.parse('Line 1\nLine 2 #12', { breaks: true, repoUrl, prs, listed });
    const withBreaksHit = cache.parse('Line 1\nLine 2 #12', {
      breaks: true,
      repoUrl,
      prs,
      listed,
    });
    expect(withBreaksHit).toBe(withBreaks);
    expect(cache.stats()).toMatchObject({
      entries: 4,
      hits: 3,
      misses: 4,
      processors: 2,
      processorBuilds: 2,
    });
  });

  it('evicts the least-recently-used entry when maxEntries is exceeded', () => {
    const cache = createChatMarkdownCache({ maxEntries: 3, maxBytes: 1024 * 1024 });
    const a1 = cache.parse('Message A');
    cache.parse('Message B');
    cache.parse('Message C');

    // Touch A so B becomes the oldest (LRU).
    expect(cache.parse('Message A')).toBe(a1);

    // Inserting D must evict B, keeping A, C, and D warm.
    cache.parse('Message D');
    expect(cache.stats().entries).toBe(3);

    const beforeHits = cache.stats().hits;
    expect(cache.parse('Message A')).toBe(a1);
    expect(cache.stats().hits).toBe(beforeHits + 1);

    const beforeMisses = cache.stats().misses;
    cache.parse('Message B');
    expect(cache.stats().misses).toBe(beforeMisses + 1);
  });

  it('enforces the byte budget and skips oversized entries without flushing warm entries', () => {
    const probe = createChatMarkdownCache();
    const smallText = 'Small warm message.';
    const smallTree = probe.parse(smallText);
    const smallBytes = estimateHastEntryBytes(`0:${smallText}`, smallTree);

    // Budget fits ~2 small entries, so a 3rd evicts the oldest by byte budget.
    const budget = smallBytes * 2 + 32;
    const cache = createChatMarkdownCache({
      maxEntries: 100,
      maxBytes: budget,
      maxEntryBytes: budget,
    });
    const m1 = cache.parse('Small warm message 1');
    const m2 = cache.parse('Small warm message 2');
    expect(cache.stats().entries).toBe(2);
    expect(cache.stats().bytes).toBeLessThanOrEqual(budget);

    // Adding a 3rd message forces byte-budget eviction of m1 while keeping m2.
    cache.parse('Small warm message 3');
    expect(cache.stats().bytes).toBeLessThanOrEqual(budget);
    expect(cache.stats().entries).toBeLessThanOrEqual(2);
    expect(cache.parse('Small warm message 2')).toBe(m2);

    // An oversized single message must parse normally without being cached or evicting warm entries.
    const entriesBefore = cache.stats().entries;
    const bytesBefore = cache.stats().bytes;
    const huge = 'Huge paragraph.\n\n'.repeat(200);
    const hugeTree = cache.parse(huge);
    expect(hugeTree.children.length).toBeGreaterThan(100);
    expect(cache.stats().entries).toBe(entriesBefore);
    expect(cache.stats().bytes).toBe(bytesBefore);
    // Warm entry m2 is still cached, while m1 remains evicted.
    expect(cache.parse('Small warm message 2')).toBe(m2);
    expect(cache.parse('Small warm message 1')).not.toBe(m1);
  });

  it('distinguishes unknown vs empty PRs and unread vs empty listed repositories in signatures', () => {
    const repoUrl = 'https://github.com/acme/widgets';
    expect(referenceSignature({ repoUrl, prs: undefined })).toBe(
      referenceSignature({ repoUrl, prs: UNKNOWN_PRS }),
    );
    expect(referenceSignature({ repoUrl, prs: UNKNOWN_PRS })).not.toBe(
      referenceSignature({ repoUrl, prs: knownPrs([]) }),
    );
    expect(referenceSignature({ repoUrl, listed: undefined })).not.toBe(
      referenceSignature({ repoUrl, listed: [] }),
    );
  });

  it('classifies reference candidates accurately without false positives on ordinary prose/paths/UUIDs', () => {
    expect(
      mayContainGitHubReference('Updated `apps/desktop/src/Markdown.tsx` and ran tests.'),
    ).toBe(false);
    expect(mayContainGitHubReference('Edited acme/hardware today; # Heading and #0.')).toBe(false);
    expect(
      mayContainGitHubReference(
        'Thread thread:615d93e3-aad0-41a6-8e1a-0fc3c787b9c5 and sha256:aaa1111.',
      ),
    ).toBe(false);

    expect(mayContainGitHubReference('Merged #12.')).toBe(true);
    expect(mayContainGitHubReference('See acme/hardware#1174.')).toBe(true);
    expect(mayContainGitHubReference('Fixed in acme/hardware@1234567.')).toBe(true);
    expect(mayContainGitHubReference('Commit 2ecdb3a landed.')).toBe(true);
    expect(mayContainGitHubReference('Inline `5a7eadc316` and _abc1234_.')).toBe(true);
  });
});

describe('Markdown reference invalidation and thread-switch caching', () => {
  const repoUrl = 'https://github.com/acme/widgets';

  it('does zero re-parses and keeps exact rendered output when references resolve on messages without reference patterns', async () => {
    const text =
      'Updated `apps/desktop/src/Markdown.tsx` for acme/widgets.\n\nNo PR numbers or SHAs here; plain text and #0.';
    const renderWith = (refs: ReferenceRepositories) =>
      act(async () => root.render(<Markdown text={text} {...refs} />));

    await renderWith({ repoUrl, prs: UNKNOWN_PRS, listed: undefined });
    const firstParagraph = container.querySelector('p');
    const afterCold = getMarkdownCacheStats();
    expect(afterCold.misses).toBe(1);
    expect(afterCold.processorBuilds).toBe(0);
    expect(jsxCalls.count).toBe(1);

    // Cold `useDetails` resolves with `prs` + `repositories`, then `listed` arrives.
    await renderWith({
      repoUrl,
      repositories: ['https://github.com/acme/hardware'],
      prs: knownPrs(['https://github.com/acme/widgets/pull/42']),
      listed: undefined,
    });
    await renderWith({
      repoUrl,
      repositories: ['https://github.com/acme/hardware'],
      prs: knownPrs(['https://github.com/acme/widgets/pull/42']),
      listed: ['https://github.com/acme/widgets', 'https://github.com/acme/hardware'],
    });

    const afterWarm = getMarkdownCacheStats();
    expect(afterWarm.misses).toBe(1);
    expect(afterWarm.hits).toBe(0);
    expect(afterWarm.processorBuilds).toBe(0);
    expect(jsxCalls.count).toBe(1);
    expect(container.querySelector('p')).toBe(firstParagraph);
  });

  it('re-parses and links when references resolve on messages containing #N, owner/repo@sha, or commit SHAs', async () => {
    const prText = 'Ready #12 and hardware #1174.';
    const renderPr = (refs: ReferenceRepositories) =>
      act(async () => root.render(<Markdown text={prText} {...refs} />));

    // Before `useDetails` resolves, bare #12 and short name stay plain.
    await renderPr({ repoUrl, prs: UNKNOWN_PRS, listed: undefined });
    expect(container.querySelectorAll('a')).toHaveLength(0);
    expect(getMarkdownCacheStats().misses).toBe(1);

    // Once `prs` and `listed` resolve, `#12` (owned PR) and `hardware #1174` re-parse and become links.
    await renderPr({
      repoUrl,
      prs: knownPrs(['https://github.com/acme/widgets/pull/12']),
      listed: ['https://github.com/acme/widgets', 'https://github.com/acme/hardware'],
    });
    expect(
      [...container.querySelectorAll('a')].map((a) => [a.textContent, a.getAttribute('href')]),
    ).toEqual([
      ['#12', 'https://github.com/acme/widgets/pull/12'],
      ['hardware #1174', 'https://github.com/acme/hardware/pull/1174'],
    ]);
    expect(getMarkdownCacheStats().misses).toBe(2);

    // Commit SHA message re-parses when `repositories` updates fallback list.
    const shaTreeBefore = parseChatMarkdown('Fixed in _abc1234_ and acme/hardware@1234567.', {
      repoUrl,
      repositories: undefined,
      prs: UNKNOWN_PRS,
    });
    const shaTreeAfter = parseChatMarkdown('Fixed in _abc1234_ and acme/hardware@1234567.', {
      repoUrl,
      repositories: ['https://github.com/acme/gitops'],
      prs: knownPrs([]),
    });
    expect(shaTreeAfter).not.toBe(shaTreeBefore);
  });

  it('hits the HAST cache with zero re-parses when unmounting and remounting messages across a thread switch', async () => {
    const refs: ReferenceRepositories = {
      repoUrl,
      prs: knownPrs([`${repoUrl}/pull/7`]),
      listed: [repoUrl],
    };
    const threadA = [
      'First reply without references.',
      'Second reply referencing #7 and `2ecdb3a`.',
    ];
    const threadB = ['Different thread content.'];

    const mountThread = (messages: string[], key: string) =>
      act(async () =>
        root.render(
          <div key={key}>
            {messages.map((text, index) => (
              <Markdown key={index} text={text} {...refs} />
            ))}
          </div>,
        ),
      );

    await mountThread(threadA, 'thread-a-1');
    expect(getMarkdownCacheStats().misses).toBe(2);
    expect(getMarkdownCacheStats().hits).toBe(0);

    await mountThread(threadB, 'thread-b');
    expect(getMarkdownCacheStats().misses).toBe(3);

    // Switching back to Thread A remounts `<Markdown>` from scratch but hits HAST cache 2/2.
    await mountThread(threadA, 'thread-a-2');
    expect(getMarkdownCacheStats().misses).toBe(3);
    expect(getMarkdownCacheStats().hits).toBe(2);
    expect(
      container.querySelector('a[href="https://github.com/acme/widgets/pull/7"]'),
    ).not.toBeNull();
  });
});
