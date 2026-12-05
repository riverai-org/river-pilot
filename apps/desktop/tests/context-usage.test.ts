import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { applyContextEvent, ContextRing, ContextUsage } from '../src/ContextUsage';
import { defaultConfig, type RuntimeEvent, type ThreadStats } from '../src/types';

const empty: ThreadStats = {
  usage: null,
  context: null,
  commands: 0,
  skillsRead: [],
  head: null,
  edits: 0,
  added: 0,
  removed: 0,
  files: [],
};
const usage = (used: number, estimated = false): RuntimeEvent => ({
  threadId: 'thread',
  kind: 'usage',
  used,
  estimated,
  window: 272000,
  trigger: 197600,
});

describe('live context usage', () => {
  it('waits for provider usage on a new thread and after compaction', () => {
    const ring = (stats: ThreadStats) =>
      renderToStaticMarkup(
        createElement(ContextRing, { stats, config: defaultConfig, open: false, toggle() {} }),
      );
    const breakdown = (stats: ThreadStats) =>
      renderToStaticMarkup(
        createElement(ContextUsage, {
          stats,
          config: defaultConfig,
          skills: { summary: '3 skills · 1 loaded', open() {} },
          close() {},
        }),
      );
    // Before a provider count the ring is still there, as the way to the
    // skills list, but it is empty: an estimate never shows as a reading.
    const waiting = ring(empty);
    expect(waiting).toContain('aria-label="Context"');
    expect(waiting).not.toMatch(/\d+%/);
    expect(waiting).not.toContain('stroke-dasharray');
    const unmeasured = (stats: ThreadStats) => {
      expect(ring(stats)).toBe(waiting);
      const popover = breakdown(stats);
      expect(popover).not.toContain('% full');
      expect(popover).toContain('Skills list');
      expect(popover).toContain('3 skills · 1 loaded');
    };
    unmeasured(empty);
    let stats = empty;
    for (const estimate of [300000, 12000]) {
      stats = applyContextEvent(stats, usage(estimate, true));
      unmeasured(stats);
    }
    stats = applyContextEvent(stats, usage(27200));
    const measured = ring(stats);
    expect(measured).toContain('10%');
    expect(measured).toContain('aria-label="Context used"');
    expect(breakdown(stats)).toContain('10% full');
    expect(breakdown(stats)).toContain('Skills list');
    stats = applyContextEvent(stats, usage(300000, true));
    expect(ring(stats)).toBe(measured);
    stats = applyContextEvent(stats, { threadId: 'thread', kind: 'compaction' });
    unmeasured(stats);
    stats = applyContextEvent(stats, usage(300000, true));
    unmeasured(stats);
    stats = applyContextEvent(stats, usage(13600));
    expect(ring(stats)).toContain('5%');
  });

  it.each([0, 1, 42])(
    'shows %i compactions independently of summary token estimates',
    (compactions) => {
      const stats = applyContextEvent(empty, usage(80000));
      for (const summary of [0, 2000]) {
        const markup = renderToStaticMarkup(
          createElement(ContextUsage, {
            stats: {
              ...stats,
              compactions,
              context: {
                system: 100,
                tools: 100,
                projectDocs: 0,
                skills: 0,
                summary,
                conversation: 4000,
              },
            },
            config: defaultConfig,
            skills: { summary: '', open() {} },
            close() {},
          }),
        );
        expect(markup).toContain(`<li>Compactions:<span class="tokens">${compactions}</span></li>`);
      }
    },
  );

  it('uses the authoritative compaction count without counting duplicate delivery or transcript markers', () => {
    const event: RuntimeEvent = { threadId: 'thread', kind: 'compaction', compactions: 43 };
    const stats = applyContextEvent({ ...empty, compactions: 42 }, event);
    expect(stats.compactions).toBe(43);
    expect(applyContextEvent(stats, event).compactions).toBe(43);
    expect(
      applyContextEvent(stats, {
        threadId: 'thread',
        kind: 'item',
        item: {
          id: 'marker',
          threadId: 'thread',
          kind: 'compaction',
          state: 'complete',
          text: '',
        },
      }),
    ).toBe(stats);
    expect(applyContextEvent(stats, usage(1000)).compactions).toBe(43);
  });

  it('keeps provider counts through alternating high and low local estimates', () => {
    let stats = applyContextEvent(empty, usage(80988));
    for (const estimate of [107455, 300000, 12000, 272000]) {
      stats = applyContextEvent(stats, usage(estimate, true));
      expect(stats.usage).toMatchObject({ used: 80988, estimated: false });
    }
    stats = applyContextEvent(stats, usage(81289));
    expect(stats.usage).toMatchObject({ used: 81289, estimated: false });
    expect(empty.usage).toBeNull();
  });

  it('accepts actual provider decreases instead of hiding them behind a high-water mark', () => {
    const stats = applyContextEvent(applyContextEvent(empty, usage(180000)), usage(80000));
    expect(stats.usage?.used).toBe(80000);
  });

  it('uses estimates before the first provider response and after explicit compaction', () => {
    let stats = applyContextEvent(empty, usage(50000, true));
    expect(stats.usage).toMatchObject({ used: 50000, estimated: true });
    stats = applyContextEvent(stats, usage(81000));
    stats = applyContextEvent(stats, { threadId: 'thread', kind: 'compaction' });
    expect(stats.usage).toBeNull();
    expect(stats.context).toBeNull();
    stats = applyContextEvent(stats, usage(20000, true));
    expect(stats.usage).toMatchObject({ used: 20000, estimated: true });
    stats = applyContextEvent(stats, usage(19000));
    expect(applyContextEvent(stats, usage(40000, true)).usage).toMatchObject({
      used: 19000,
      estimated: false,
    });
  });

  it('updates model limits without substituting an estimate for the provider count', () => {
    const stats = applyContextEvent(empty, usage(80000));
    expect(
      applyContextEvent(stats, { ...usage(120000, true), window: 1000000, trigger: 780000 }).usage,
    ).toEqual({ used: 80000, estimated: false, window: 1000000, trigger: 780000 });
  });

  it('updates the breakdown independently and clears it on compaction', () => {
    const measured = applyContextEvent(empty, usage(80000));
    const breakdown = {
      system: 100,
      tools: 200,
      skills: 300,
      projectDocs: 400,
      summary: 500,
      conversation: 1000,
    };
    const stats = applyContextEvent(measured, { threadId: 'thread', kind: 'context', breakdown });
    expect(stats.context).toEqual(breakdown);
    expect(stats.usage).toBe(measured.usage);
    expect(applyContextEvent(stats, { threadId: 'thread', kind: 'compaction' }).context).toBeNull();
    expect(applyContextEvent(stats, { threadId: 'thread', kind: 'status' })).toBe(stats);
  });
});
