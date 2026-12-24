import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { rememberEfforts } from '../src/models';
import { describe, expect, it } from 'vitest';
import { ThreadFamily } from '../src/ThreadFamily';
import { SubagentHistory } from '../src/SubagentHistory';
import {
  applyDerivedOverlay,
  branchContains,
  createdPosition,
  defaultThreadModel,
  delegatedCounts,
  dropThreads,
  familyDropPosition,
  orderedWhileClosing,
  keepCreated,
  retiredThreadGroups,
  threadSegments,
  threadTree,
  warpActivity,
  workspaceSource,
} from '../src/threadTree';
import { receiveRow, type Intent } from '../src/state';
import type { Snapshot, Thread } from '../src/types';

const thread = (id: string, patch: Partial<Thread> = {}): Thread => ({
  id,
  title: id,
  cwd: '/repo',
  model: 'test',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: 'warp',
  ...patch,
});

describe('warp activity', () => {
  it('counts running, idle and waiting threads, a delegating parent as idle, as the status board does', () => {
    const threads = [
      thread('parent', { status: 'delegating' }),
      thread('child', { parent: 'parent', status: 'running', delegation: 'working' }),
      thread('nested', { parent: 'child', status: 'running', delegation: 'working' }),
      thread('input', { parent: 'parent', status: 'waiting' }),
      thread('backlog', { placement: 'backlog', status: 'running' }),
      thread('finished', { parent: 'parent', status: 'running', delegation: 'finished' }),
      thread('other', { warp: 'other', status: 'running' }),
      thread('ungrouped', { warp: null, status: 'running' }),
    ];
    expect(warpActivity(threads)).toEqual(
      new Map([
        ['warp', { running: 3, idle: 1, waiting: 1 }],
        ['other', { running: 1, idle: 0, waiting: 0 }],
      ]),
    );
  });

  it('counts idle and result-ready threads as idle and leaves stopped, failed and retired ones out', () => {
    const stopped = ['failed', 'disconnected', 'killed'].map((status) =>
      thread(status, { status: status as Thread['status'] }),
    );
    stopped.push(thread('retired', { status: 'idle', placement: 'retired' }));
    stopped.push(thread('retired-reviewer', { status: 'running', placement: 'retired' }));
    expect(warpActivity(stopped).size).toBe(0);
    const idle = [
      thread('idle', { status: 'idle' }),
      thread('ready', { status: 'idle', delegation: 'result_ready' }),
    ];
    expect(warpActivity(idle).get('warp')).toEqual({ running: 0, idle: 2, waiting: 0 });
  });

  it('moves counts when a thread changes warp or starts waiting for input', () => {
    const member = thread('member', { status: 'running' });
    expect(warpActivity([member]).get('warp')).toEqual({ running: 1, idle: 0, waiting: 0 });
    member.warp = 'other';
    member.status = 'waiting';
    expect(warpActivity([member])).toEqual(
      new Map([['other', { running: 0, idle: 0, waiting: 1 }]]),
    );
    member.status = 'idle';
    expect(warpActivity([member])).toEqual(
      new Map([['other', { running: 0, idle: 1, waiting: 0 }]]),
    );
  });
});

describe('pending thread slots', () => {
  it('keeps threads pending in one warp in creation order, before the next thread', () => {
    const threads = [
      thread('member', { position: 0 }),
      thread('next', { position: 1, warp: null }),
    ];
    const positions: number[] = [];
    for (const id of ['first', 'second', 'third']) {
      const position = createdPosition(threads, 'warp');
      positions.push(position);
      threads.push(thread(id, { position }));
    }
    expect(positions).toEqual([...positions].sort((a, b) => a - b));
    expect(new Set(positions).size).toBe(3);
    expect(positions.every((position) => position > 0 && position < 1)).toBe(true);
  });

  it('puts a thread with no warp, or in a warp with no active thread, after every thread', () => {
    const threads = [
      thread('member', { position: 0 }),
      thread('retired', { position: 4, placement: 'retired' }),
    ];
    expect(createdPosition(threads, null)).toBe(5);
    expect(createdPosition(threads, 'empty')).toBe(5);
  });
});

describe('held creates', () => {
  it('lays a create whose answer was lost after a later create, so the later one keeps the slot its host gives it', () => {
    const host = [thread('a', { position: 0, warp: null })];
    const lost = thread('lost', { position: 1, warp: null });
    const later = thread('later', { position: createdPosition(host, null), warp: null });
    const order = (shown: Thread[]) =>
      keepCreated(shown, [...host, lost, later], new Set(['lost', 'later']), new Set(['lost'])).map(
        ({ id }) => id,
      );
    expect(order(host)).toEqual(['a', 'later', 'lost']);
    expect(order([...host, later])).toEqual(['a', 'later', 'lost']);
  });

  it('drops a discarded create, and shows its host row arriving later as an ordinary row where its host put it', () => {
    const a = thread('a', { position: 0, warp: null });
    const held = thread('lost', { position: 1, warp: null });
    const kept = new Set(['lost']);
    const uncertain = new Set(['lost']);
    const rows = (shown: Thread[], current: Thread[]) =>
      keepCreated(shown, current, kept, uncertain).map(({ id, position }) => `${id}@${position}`);
    expect(rows([a], [a, held])).toEqual(['a@0', 'lost@1']);
    kept.delete('lost');
    uncertain.delete('lost');
    expect(rows([a], [a, held])).toEqual(['a@0']);
    expect(rows([a, thread('lost', { position: 7, warp: null })], [a])).toEqual(['a@0', 'lost@7']);
  });
});

describe('active warp blocks', () => {
  const warps = [
    { id: 'inception', name: 'River Pilot CoS inception', color: 0 },
    { id: 'staff', name: 'Staff', color: 1 },
  ];
  const blocks = (threads: Thread[]) =>
    threadSegments(threadTree(threads), warps, 'active').map((segment) => [
      segment.warp?.id,
      segment.branches.map((branch) => branch.thread.id),
    ]);

  it('draws each warp once even while its threads are not contiguous', () => {
    const threads = [
      thread('chief', { warp: 'inception', position: 0 }),
      thread('worker', { warp: 'staff', position: 1 }),
      thread('reviewer', { warp: 'staff', position: 2 }),
      thread('janitor', { warp: 'inception', position: 3 }),
      thread('solo', { warp: null, position: 4 }),
      thread('late', { warp: 'staff', position: 5 }),
    ];
    expect(blocks(threads)).toEqual([
      ['inception', ['chief', 'janitor']],
      ['staff', ['worker', 'reviewer', 'late']],
      [undefined, ['solo']],
    ]);
  });

  it('keeps backlog rows separate and retired blocks per family', () => {
    const threads = [
      thread('a', { warp: 'staff', placement: 'backlog', position: 0 }),
      thread('b', { warp: 'staff', placement: 'backlog', position: 1 }),
    ];
    expect(
      threadSegments(threadTree(threads), warps, 'backlog').map((segment) =>
        segment.branches.map((branch) => branch.thread.id),
      ),
    ).toEqual([['a'], ['b']]);
  });
});

describe('retired thread recency', () => {
  const used = (day: number) => `2026-09-${String(day).padStart(2, '0')}T12:00:00.000Z`;
  const warps = [{ id: 'warp', name: 'Related work', color: 0 }];
  const order = (placement: Thread['placement'], threads: Thread[]) =>
    threadSegments(threadTree(threads), warps, placement).map((segment) =>
      segment.branches.map((branch) => branch.thread.id),
    );

  it('sorts newest use first without changing stored positions', () => {
    const threads = [1, 3, 2].map((day, position) =>
      thread(String(day), { placement: 'retired', warp: null, position, lastUsedAt: used(day) }),
    );
    expect(order('retired', threads)).toEqual([['3'], ['2'], ['1']]);
    expect(threads.map((thread) => thread.position)).toEqual([0, 1, 2]);
  });

  it('interleaves warp members with other threads by newest use', () => {
    const threads = [
      thread('older', { placement: 'retired', lastUsedAt: used(1) }),
      thread('solo', { placement: 'retired', warp: null, lastUsedAt: used(2) }),
      thread('newer', { placement: 'retired', lastUsedAt: used(3) }),
    ];
    expect(order('retired', threads)).toEqual([['newer'], ['solo'], ['older']]);
    threads[1].lastUsedAt = used(4);
    expect(order('retired', threads)).toEqual([['solo'], ['newer'], ['older']]);
  });

  it('uses descendant activity without detaching subagents from their parent', () => {
    const threads = [
      thread('parent', { placement: 'retired', warp: null, lastUsedAt: used(1) }),
      thread('child', { parent: 'parent', placement: 'retired', warp: null, lastUsedAt: used(3) }),
      thread('solo', { placement: 'retired', warp: null, lastUsedAt: used(2) }),
    ];
    expect(order('retired', threads)).toEqual([['parent'], ['solo']]);
  });

  it.each(['active', 'backlog'] as const)('preserves manual %s order', (placement) => {
    const threads = [1, 3, 2].map((day) =>
      thread(String(day), { placement, warp: null, lastUsedAt: used(day) }),
    );
    expect(order(placement, threads)).toEqual([['1'], ['3'], ['2']]);
  });

  it('groups adjacent active warp members but leaves backlog rows separate', () => {
    for (const placement of ['active', 'backlog'] as const) {
      const threads = ['first', 'second'].map((id) => thread(id, { placement }));
      expect(order(placement, threads)).toEqual(
        placement === 'active' ? [['first', 'second']] : [['first'], ['second']],
      );
    }
  });

  it('keeps tied or absent timestamps stable', () => {
    const threads = ['b', 'a'].map((id) => thread(id, { placement: 'retired', warp: null }));
    expect(order('retired', threads)).toEqual([['b'], ['a']]);
    threads.forEach((thread) => {
      thread.lastUsedAt = used(1);
    });
    expect(order('retired', threads)).toEqual([['b'], ['a']]);
  });
});

describe('retired date groups', () => {
  const now = new Date(2026, 0, 10, 12);
  const retired = (id: string, date?: Date, patch: Partial<Thread> = {}) =>
    thread(id, { placement: 'retired', warp: null, lastUsedAt: date?.toISOString(), ...patch });
  const ids = (groups: ReturnType<typeof retiredThreadGroups>) =>
    groups.map((group) =>
      group.segments.flatMap((segment) => segment.branches.map((b) => b.thread.id)),
    );

  it('puts the last seven days first, then local calendar months newest first', () => {
    const roots = threadTree([
      retired('last-year', new Date(2025, 0, 10, 12)),
      retired('december', new Date(2025, 11, 31, 23, 59)),
      retired('january', new Date(2026, 0, 3, 11, 59, 59)),
      retired('boundary', new Date(2026, 0, 3, 12)),
      retired('today', now),
      retired('new-year', new Date(2026, 0, 1, 0, 1)),
      thread('active', { lastUsedAt: now.toISOString() }),
    ]);
    const groups = retiredThreadGroups(roots, [], now);
    expect(ids(groups)).toEqual([
      ['today', 'boundary'],
      ['january', 'new-year'],
      ['december'],
      ['last-year'],
    ]);
    const month = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' });
    expect(groups.map((group) => group.label)).toEqual([
      'Last 7 days',
      month.format(now),
      month.format(new Date(2025, 11, 1)),
      month.format(new Date(2025, 0, 1)),
    ]);
  });

  it('dates each warp family separately while keeping its descendants attached', () => {
    const roots = threadTree([
      retired('parent', new Date(2025, 0, 1), { warp: 'warp' }),
      retired('child', now, { warp: 'warp', parent: 'parent' }),
      retired('sibling', new Date(2025, 11, 1), { warp: 'warp' }),
      retired('solo', new Date(2025, 11, 2)),
    ]);
    const warps = [{ id: 'warp', name: 'Related work', color: 0 }];
    const groups = retiredThreadGroups(roots, warps, now);
    expect(ids(groups)).toEqual([['parent'], ['solo', 'sibling']]);
    expect(groups[0].segments[0].branches[0].children[0].thread.id).toBe('child');
  });

  it('omits empty groups and retains threads without dates at the end', () => {
    expect(retiredThreadGroups([], [], now)).toEqual([]);
    const groups = retiredThreadGroups(
      threadTree([retired('undated'), retired('older', new Date(2025, 11, 1))]),
      [],
      now,
    );
    expect(ids(groups)).toEqual([['older'], ['undated']]);
    expect(groups.at(-1)?.label).toBe('Unknown date');
    expect(groups.some((group) => group.key === 'recent')).toBe(false);
  });
});

describe('delegated thread sidebar', () => {
  it.each([
    'failed',
    'disconnected',
    'killed',
    'waiting',
    'running',
    'delegating',
    'idle',
  ] as const)('shows %s descendants without an extra disclosure row', (status) => {
    const [branch] = threadTree([
      thread('parent'),
      thread('child', { parent: 'parent', delegation: 'working' }),
      thread('nested', { parent: 'child', status, delegation: 'working' }),
    ]);
    const rows: Thread[] = [];
    const markup = renderToStaticMarkup(
      createElement(ThreadFamily, {
        branch,
        selected: 'parent',
        renderRow: (node) => {
          rows.push(node.thread);
          return null;
        },
      }),
    );
    expect(rows.map((row) => row.id)).toEqual(['parent', 'child', 'nested']);
    expect(rows[2].status).toBe(status);
    expect(markup).not.toContain('<button');
    expect(markup).toContain('role="group"');
  });

  it.each(['parent', 'nested'])(
    'expands every descendant regardless of selection (%s)',
    (selected) => {
      const [branch] = threadTree([
        thread('parent'),
        thread('first', { parent: 'parent', delegation: 'working' }),
        thread('second', { parent: 'parent', delegation: 'working' }),
        thread('nested', { parent: 'first', delegation: 'working' }),
      ]);
      const rows: { id: string; depth: number }[] = [];
      renderToStaticMarkup(
        createElement(ThreadFamily, {
          branch,
          selected,
          renderRow: (node, depth) => {
            rows.push({ id: node.thread.id, depth });
            return createElement('div', null, node.thread.title);
          },
        }),
      );
      expect(rows).toEqual([
        { id: 'parent', depth: 0 },
        { id: 'first', depth: 1 },
        { id: 'nested', depth: 2 },
        { id: 'second', depth: 1 },
      ]);
    },
  );
  it.each([
    ['parent', false],
    ['done', true],
  ])('reveals finished children only for selection (%s)', (selected, visible) => {
    const [branch] = threadTree([
      thread('parent'),
      thread('done', { title: 'Done work', parent: 'parent', delegation: 'finished' }),
    ]);
    const markup = renderToStaticMarkup(
      createElement(ThreadFamily, {
        branch,
        selected,
        renderRow: (node, depth) =>
          createElement(
            'div',
            { 'data-thread': node.thread.id, 'data-depth': depth },
            node.thread.title,
          ),
      }),
    );
    expect(markup.includes('data-thread="done"')).toBe(visible);
    expect(markup).toContain('data-thread="parent"');
    expect(markup.includes('class="delegated-threads"')).toBe(visible);
  });
  it('keeps accepted siblings out of the active family', () => {
    const [branch] = threadTree([
      thread('parent'),
      thread('working', { parent: 'parent', delegation: 'working' }),
      thread('finished', { parent: 'parent', delegation: 'finished', placement: 'retired' }),
    ]);
    const rows: string[] = [];
    const markup = renderToStaticMarkup(
      createElement(ThreadFamily, {
        branch,
        selected: 'parent',
        renderRow: (node) => {
          rows.push(node.thread.id);
          return null;
        },
      }),
    );
    expect(rows).toEqual(['parent', 'working']);
    expect(markup).not.toContain('<button');
  });
  it('renders a wide family in source order, including a selected retired child', () => {
    const children = Array.from({ length: 12 }, (_, index) =>
      thread(`child-${index}`, {
        parent: 'parent',
        delegation: index === 11 ? 'finished' : 'working',
        placement: index === 11 ? 'retired' : 'active',
      }),
    );
    const [branch] = threadTree([thread('parent'), ...children]);
    const rows: string[] = [];
    renderToStaticMarkup(
      createElement(ThreadFamily, {
        branch,
        selected: 'child-11',
        renderRow: (node) => {
          rows.push(node.thread.id);
          return null;
        },
      }),
    );
    expect(rows).toEqual(['parent', ...children.map((child) => child.id)]);
  });
  it('lists only the parent’s accepted children in history', () => {
    const parent = thread('parent');
    const markup = renderToStaticMarkup(
      createElement(SubagentHistory, {
        parent,
        threads: [
          parent,
          thread('Accepted work', {
            parent: 'parent',
            delegation: 'finished',
            placement: 'retired',
          }),
          thread('Unreviewed work', { parent: 'parent', delegation: 'result_ready' }),
          thread('Other parent’s work', { parent: 'other', delegation: 'finished' }),
        ],
        close: () => undefined,
        select: () => undefined,
      }),
    );
    expect(markup).toContain('Accepted work');
    expect(markup).not.toContain('Unreviewed work');
    expect(markup).not.toContain('Other parent');
  });
  it('nests children under their parent without adding top-level active rows', () => {
    const roots = threadTree([
      thread('parent'),
      thread('other'),
      thread('child', { parent: 'parent', delegation: 'working' }),
      thread('nested', { parent: 'child', delegation: 'working' }),
    ]);
    expect(roots.map((node) => node.thread.id)).toEqual(['parent', 'other']);
    expect(roots[0].children[0].thread.id).toBe('child');
    expect(roots[0].children[0].children[0].thread.id).toBe('nested');
    expect(branchContains(roots[0], 'nested')).toBe(true);
    expect(branchContains(roots[1], 'nested')).toBe(false);
  });
  it('retains finished children beneath active parents rather than as retired roots', () => {
    const roots = threadTree([
      thread('parent'),
      thread('done', { parent: 'parent', delegation: 'finished', placement: 'retired' }),
    ]);
    expect(roots).toHaveLength(1);
    expect(roots[0].children[0].thread.id).toBe('done');
  });
  it('keeps orphaned, cross-warp, and unresolved retired-parent work visible', () => {
    const roots = threadTree([
      thread('retired', { placement: 'retired' }),
      thread('orphan', { parent: 'missing' }),
      thread('active-child', { parent: 'retired', delegation: 'working' }),
      thread('cross-warp', { parent: 'retired', warp: 'other' }),
    ]);
    expect(roots.map((node) => node.thread.id)).toEqual([
      'retired',
      'orphan',
      'active-child',
      'cross-warp',
    ]);
  });
  it('does not hide malformed cyclic families', () => {
    const roots = threadTree([
      thread('a', { parent: 'b' }),
      thread('b', { parent: 'a' }),
      thread('self', { parent: 'self' }),
    ]);
    expect(roots).toHaveLength(3);
    expect(roots.every((root) => root.children.length === 0)).toBe(true);
  });
  it('counts working, result-ready, and blocked descendants but not accepted work', () => {
    const [root] = threadTree([
      thread('parent'),
      thread('working', { parent: 'parent', status: 'running', delegation: 'working' }),
      thread('ready', { parent: 'parent', delegation: 'result_ready' }),
      thread('blocked', { parent: 'working', status: 'waiting', delegation: 'working' }),
      thread('finished', { parent: 'parent', delegation: 'finished' }),
    ]);
    expect(delegatedCounts(root)).toEqual({ working: 1, ready: 1, blocked: 1 });
  });
  it('counts an acknowledged standing child as working, not awaiting review', () => {
    // Its parent accepted its last delivery without ending the delegation.
    const [root] = threadTree([
      thread('parent'),
      thread('standing', { parent: 'parent', delegation: 'result_ready', acknowledged: 'd1' }),
    ]);
    expect(delegatedCounts(root)).toEqual({ working: 1, ready: 0, blocked: 0 });
  });
  it('does not count team conversations as delegated work', () => {
    const published = {
      agent: 'support',
      conversation: 'c1',
      caller: { login: 'ada@example.com' },
    };
    const [root] = threadTree([
      thread('support'),
      thread('idle', { parent: 'support', published }),
      thread('running', { parent: 'support', status: 'running', published }),
    ]);
    expect(delegatedCounts(root)).toEqual({ working: 0, ready: 0, blocked: 0 });
  });
  it('makes an independent thread a root without losing its children', () => {
    const [parent, independent] = threadTree([
      thread('parent'),
      thread('independent'),
      thread('child', { parent: 'independent' }),
    ]);
    expect(parent.children).toHaveLength(0);
    expect(independent.children[0].thread.id).toBe('child');
  });
  it('maps family drops to physical positions without counting the moving descendants', () => {
    const threads = [
      thread('a'),
      thread('a-child', { parent: 'a' }),
      thread('b'),
      thread('b-child', { parent: 'b' }),
      thread('c'),
    ];
    const roots = threadTree(threads);
    expect(familyDropPosition(threads, roots[0], roots, 1)).toBe(2);
    expect(familyDropPosition(threads, roots[2], roots, 0)).toBe(0);
    expect(familyDropPosition(threads, roots[0], roots, 2)).toBe(3);
  });
  it('stops counting a local close its host answered, but not a replica the owner closed', () => {
    const local = thread('local', { position: 1, warp: null });
    const replica = thread('replica', { position: 2, warp: null, host: 'linked-host' });
    const pending = thread('pending', { position: 3, warp: null });
    const held = new Map([local, replica, pending].map((each) => [each.id, each]));
    const ordered = orderedWhileClosing(
      ['local', 'replica', 'pending'],
      new Set(['local', 'replica']),
      held,
      (each) => !each.host,
    );
    expect(ordered.map((each) => each.id)).toEqual(['replica', 'pending']);
  });
  it('counts a thread hidden while its close is on the way, which the host still orders', () => {
    const host = [
      thread('a', { position: 0, warp: null }),
      thread('b', { position: 1, warp: null }),
      thread('closing', { position: 2, warp: null, host: 'vm', untitled: true }),
      thread('c', { position: 3, warp: null }),
    ];
    const shown = host.filter((each) => each.id !== 'closing');
    const roots = threadTree(shown);
    const last = roots.length - 1;
    // Dropped after `c`: the host inserts at this index among its other threads, `closing` included.
    expect(familyDropPosition(dropThreads(shown, [host[2]]), roots[0], roots, last)).toBe(3);
  });
});

describe('reviewer sidebar', () => {
  const reviewer = (id: string, author: string, patch: Partial<Thread> = {}) =>
    thread(id, { title: `Review: ${id}`, role: { kind: 'reviewer', author }, ...patch });
  const warps = [{ id: 'warp', name: 'Project', color: 0 }];

  it('nests a live top-level reviewer under its author like a subthread', () => {
    const roots = threadTree([
      thread('author'),
      thread('other'),
      reviewer('branch', 'author', { status: 'running' }),
    ]);
    expect(roots.map((node) => node.thread.id)).toEqual(['author', 'other']);
    expect(roots[0].children.map((node) => node.thread.id)).toEqual(['branch']);
    expect(threadSegments(roots, warps, 'active').map((s) => s.branches.length)).toEqual([2]);
    expect(delegatedCounts(roots[0])).toEqual({ working: 1, ready: 0, blocked: 0 });
  });

  it('counts a failed reviewer as blocked and an idle one as nothing to accept', () => {
    const [failed] = threadTree([thread('author'), reviewer('r', 'author', { status: 'failed' })]);
    expect(delegatedCounts(failed)).toEqual({ working: 0, ready: 0, blocked: 1 });
    const [idle] = threadTree([thread('author'), reviewer('r', 'author')]);
    expect(delegatedCounts(idle)).toEqual({ working: 0, ready: 0, blocked: 0 });
  });

  it('counts an idle child reviewer still working or awaiting acceptance', () => {
    const child = (delegation: Thread['delegation']) =>
      threadTree([thread('author'), reviewer('r', 'author', { parent: 'author', delegation })])[0];
    expect(delegatedCounts(child('working'))).toEqual({ working: 1, ready: 0, blocked: 0 });
    expect(delegatedCounts(child('result_ready'))).toEqual({ working: 0, ready: 1, blocked: 0 });
  });

  it('ignores finished or retired reviewers even when they ended failed or killed', () => {
    const [finishedRetired] = threadTree([
      thread('author'),
      reviewer('killed', 'author', {
        parent: 'author',
        delegation: 'finished',
        placement: 'retired',
        status: 'killed',
      }),
      reviewer('failed', 'author', {
        parent: 'author',
        delegation: 'finished',
        placement: 'retired',
        status: 'failed',
      }),
    ]);
    expect(finishedRetired.children).toHaveLength(2);
    expect(delegatedCounts(finishedRetired)).toEqual({ working: 0, ready: 0, blocked: 0 });

    const [finishedActive] = threadTree([
      thread('author'),
      reviewer('done', 'author', {
        parent: 'author',
        delegation: 'finished',
        status: 'failed',
      }),
    ]);
    expect(delegatedCounts(finishedActive)).toEqual({ working: 0, ready: 0, blocked: 0 });

    const [retiredFamily] = threadTree([
      thread('author', { placement: 'retired' }),
      reviewer('stopped', 'author', {
        parent: 'author',
        placement: 'retired',
        status: 'killed',
      }),
    ]);
    expect(delegatedCounts(retiredFamily)).toEqual({ working: 0, ready: 0, blocked: 0 });

    const [liveUnderFinished] = threadTree([
      thread('author'),
      thread('worker', { parent: 'author', delegation: 'finished' }),
      reviewer('r', 'worker', { status: 'waiting' }),
    ]);
    expect(delegatedCounts(liveUnderFinished)).toEqual({ working: 0, ready: 0, blocked: 1 });
  });

  it('lists a retired reviewer under Retired on its own, not beneath its author', () => {
    const roots = threadTree([
      thread('author'),
      reviewer('done', 'author', { placement: 'retired', lastUsedAt: '2026-09-01T00:00:00Z' }),
    ]);
    expect(roots.map((node) => node.thread.id)).toEqual(['author', 'done']);
    expect(roots[0].children).toHaveLength(0);
    expect(threadSegments(roots, warps, 'retired').map((s) => s.branches[0].thread.id)).toEqual([
      'done',
    ]);
  });

  it('keeps a reviewer a root when its author is missing, elsewhere, or a cycle', () => {
    const roots = threadTree([
      reviewer('orphan', 'missing'),
      thread('backlogged', { placement: 'backlog' }),
      reviewer('placed', 'backlogged'),
      thread('abroad', { warp: 'other' }),
      reviewer('crossed', 'abroad'),
      reviewer('a', 'b'),
      reviewer('b', 'a'),
    ]);
    expect(roots.map((node) => node.thread.id)).toEqual([
      'orphan',
      'backlogged',
      'placed',
      'abroad',
      'crossed',
      'a',
      'b',
    ]);
  });

  it('nests a reviewer under a delegated child that spawned it', () => {
    const [root] = threadTree([
      thread('parent'),
      thread('worker', { parent: 'parent', delegation: 'working' }),
      reviewer('r', 'worker', { status: 'running' }),
    ]);
    expect(root.children[0].children[0].thread.id).toBe('r');
    expect(delegatedCounts(root)).toEqual({ working: 2, ready: 0, blocked: 0 });
  });
});

describe('defaultThreadModel', () => {
  it('uses the configured default model and effort', () => {
    expect(defaultThreadModel({ model: 'gemini-4-neon', effort: 'xhigh' })).toEqual({
      model: 'gemini-4-neon',
      effort: 'xhigh',
    });
  });

  it('clamps the effort to one the default model supports when listed', () => {
    rememberEfforts([
      { id: 'google/gemini-3-pro', api: 'interactions', efforts: ['low', 'medium', 'high'] },
    ]);
    expect(defaultThreadModel({ model: 'google/gemini-3-pro', effort: 'xhigh' })).toEqual({
      model: 'google/gemini-3-pro',
      effort: 'high',
    });
  });

  it('preserves a configured effort such as max before the catalog has loaded that model', () => {
    expect(defaultThreadModel({ model: 'hosted/unloaded-max-model', effort: 'max' })).toEqual({
      model: 'hosted/unloaded-max-model',
      effort: 'max',
    });
  });
});

describe('workspaceSource', () => {
  const failed = {
    state: 'failed' as const,
    detail: 'Workspace missing',
    reason: 'repository_missing' as const,
  };
  const older = thread('older', { lastUsedAt: '2026-11-01T00:00:00Z' });
  const newer = thread('newer', { lastUsedAt: '2026-11-02T00:00:00Z' });
  const missing = thread('missing', { lastUsedAt: '2026-11-03T00:00:00Z', setup: failed });
  const remote = thread('remote', { lastUsedAt: '2026-11-04T00:00:00Z', remote: 'mac' });
  const retired = thread('retired', { lastUsedAt: '2026-11-05T00:00:00Z', placement: 'retired' });
  const binding = thread('binding', {
    lastUsedAt: '2026-11-06T00:00:00Z',
    setup: { state: 'preparing', detail: 'Binding the workspace' },
  });

  it('prefers the selected thread, else the most recently used one', () => {
    expect(workspaceSource([older, newer], older, new Set())?.id).toBe('older');
    expect(workspaceSource([older, newer], undefined, new Set())?.id).toBe('newer');
    expect(workspaceSource([older, newer], undefined, new Set(['newer']))?.id).toBe('older');
  });

  it('skips retired, unready and remote threads', () => {
    const threads = [older, newer, missing, remote, retired, binding];
    expect(workspaceSource(threads, missing, new Set())?.id).toBe('newer');
    expect(workspaceSource(threads, remote, new Set())?.id).toBe('newer');
    expect(workspaceSource(threads, retired, new Set())?.id).toBe('newer');
    expect(workspaceSource(threads, binding, new Set())?.id).toBe('newer');
    expect(
      workspaceSource([missing, remote, retired, binding], undefined, new Set()),
    ).toBeUndefined();
  });
});

describe('applyDerivedOverlay', () => {
  it('keeps optimistic overlays consistent if a confirming peer event settles refs before React flushes', () => {
    const staleRow: Thread = thread('renamed', {
      title: 'Dropped rename',
      unread: true,
      rev: 5,
    });
    const confirmingRow: Thread = {
      ...staleRow,
      title: 'Slow rename',
      unread: false,
      rev: 6,
    };
    const provisional: Thread = thread('provisional', { title: 'New peer thread', position: 1 });
    const held = new Map<string, Thread>([['renamed', staleRow]]);
    const intent: Intent = {
      id: 'rename-1',
      threadId: 'renamed',
      action: { action: 'set_title', id: 'renamed', title: 'Slow rename' },
      at: 1,
      rev: 6,
    };
    const pending = new Map<string, Intent>([[intent.id, intent]]);
    const reading = new Set<string>(['renamed']);
    const awaiting = new Set<string>(['provisional']);
    const uncertain = new Map<string, number>();
    const closing = new Set<string>();
    const current: Snapshot = {
      threads: [{ ...staleRow, title: 'Slow rename', unread: false }, provisional],
      items: [],
      queued: [],
      alerts: {},
      activity: {},
      inboxPending: {},
    };

    // Queued repaint captures stale derived rows while the confirming event has not landed yet.
    const staleDerived = {
      threads: [staleRow],
      items: [],
      queued: [],
      alerts: {},
      activity: {},
      inboxPending: {},
    };
    const queuedUpdater = applyDerivedOverlay(staleDerived, {
      awaiting,
      uncertain,
      reading,
      hiddenAlerts: [],
      pending: pending.values(),
      closing,
    });

    // Before React executes `queuedUpdater`, a peer event confirms the rename, clears the read hold,
    // and confirms the provisional thread while deferring its own repaint to the next frame.
    receiveRow(held, pending, confirmingRow);
    reading.delete('renamed');
    awaiting.delete('provisional');
    expect(pending.size).toBe(0);

    // Flushing the queued updater (including a second StrictMode pass) must not flash stale state.
    for (const rendered of [queuedUpdater(current), queuedUpdater(current)]) {
      expect(rendered.threads.find((t) => t.id === 'renamed')).toMatchObject({
        title: 'Slow rename',
        unread: false,
      });
      expect(rendered.threads.map((t) => t.id)).toContain('provisional');
    }

    // The next frame's repaint applies the confirming rows cleanly with empty overlays.
    const freshDerived = {
      threads: [confirmingRow, provisional],
      items: [],
      queued: [],
      alerts: {},
      activity: {},
      inboxPending: {},
    };
    const next = applyDerivedOverlay(freshDerived, {
      awaiting,
      uncertain,
      reading,
      hiddenAlerts: [],
      pending: pending.values(),
      closing,
    })(current);
    expect(next.threads.find((t) => t.id === 'renamed')).toMatchObject({
      title: 'Slow rename',
      unread: false,
      rev: 6,
    });
    expect(next.threads.map((t) => t.id)).toContain('provisional');
  });
});
