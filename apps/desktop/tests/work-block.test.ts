import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { groupWork, WorkContent } from '../src/WorkBlock';
import { createdPlan } from '../src/transcriptView';
import type { Item } from '../src/types';

const item = (id: string, kind: Item['kind'], patch: Partial<Item> = {}): Item => ({
  id,
  kind,
  threadId: 'thread',
  state: 'complete',
  text: '',
  ...patch,
});
const runs = (items: Item[], continuing = true) =>
  groupWork(items, continuing).filter((entry) => entry.kind === 'work');

describe('work runs', () => {
  it('numbers compactions across work blocks and restores the count from history', () => {
    const history = [
      item('first', 'compaction'),
      item('tool', 'tool'),
      item('second', 'compaction'),
      item('reply', 'assistant', { text: 'Ready' }),
      item('user', 'user'),
      item('third', 'compaction'),
      item('plan', 'tool', { tool: { name: 'create_plan', arguments: {} } }),
      item('fourth', 'compaction'),
    ];
    const numbers = (items: Item[]) =>
      runs(items).flatMap((run) => {
        const markup = renderToStaticMarkup(createElement(WorkContent, { run }));
        return [...markup.matchAll(/<span>Context compacted x(\d+)<\/span>/g)].map((match) =>
          Number(match[1]),
        );
      });
    expect(runs(history).map((run) => run.compactionsBefore)).toEqual([0, 2, 3]);
    expect(numbers(history)).toEqual([1, 2, 3, 4]);
    expect(numbers(JSON.parse(JSON.stringify(history)))).toEqual([1, 2, 3, 4]);
    expect(numbers([item('new-thread', 'compaction', { threadId: 'another-thread' })])).toEqual([
      1,
    ]);
  });

  it.each(['create_plan', 'create_brief'])(
    'keeps a saved %s outside folded work without inventing links for failures',
    (name) => {
      const plan = { id: 'plan-id', title: '計画', summary: 'Résumé du plan' };
      const saved = item('saved', 'tool', {
        tool: { name, arguments: {}, output: JSON.stringify(plan) },
      });
      const grouped = groupWork(
        [
          item('thought', 'reasoning'),
          saved,
          item('reply', 'assistant', { text: 'Ready for review.' }),
        ],
        false,
      );
      expect(grouped.map((entry) => entry.kind)).toEqual(['work', 'tool', 'assistant']);
      expect(grouped[1]).toBe(saved);
      expect(createdPlan(saved)).toEqual(plan);
      expect(createdPlan({ ...saved, state: 'running' })).toBeUndefined();
      for (const output of ['Failed to save plan', '{}', '{"id":12}', 'null'])
        expect(createdPlan({ ...saved, tool: { ...saved.tool!, output } })).toBeUndefined();
      expect(createdPlan({ ...saved, tool: { ...saved.tool!, name: 'bash' } })).toBeUndefined();
    },
  );
  it('folds every viewed image into its work run with the reads around it', () => {
    const viewed = item('view', 'tool', {
      tool: {
        name: 'view_image',
        arguments: { path: 'out/chart.png' },
        output: 'Image /repo/out/chart.png attached to the next message.',
      },
      attachments: [
        { path: '/data/captures/t/view.png', name: 'view.png', mediaType: 'image/png' },
      ],
    });
    const thought = item('thought', 'reasoning');
    const read = item('read', 'tool', { tool: { name: 'read_file', arguments: { path: 'a.ts' } } });
    const reply = item('reply', 'assistant', { text: 'The chart trends up.' });
    const grouped = groupWork([thought, viewed, read, reply], false);
    expect(grouped.map((entry) => entry.kind)).toEqual(['work', 'assistant']);
    expect(grouped[0]).toMatchObject({ kind: 'work', items: [thought, viewed, read] });
  });
  it('shows inherited plan creation as history rather than a child-owned plan card', () => {
    const inherited = item('saved', 'tool', {
      originThreadId: 'source',
      tool: {
        name: 'create_plan',
        arguments: {},
        output: JSON.stringify({ id: 'source-plan', title: 'Plan' }),
      },
    });
    const grouped = groupWork([inherited], false);
    expect(grouped).toHaveLength(1);
    expect(grouped[0].kind).toBe('work');
    expect(runs([inherited], false)[0].items).toEqual([inherited]);
  });
  it('groups a stretch of work up to a visible reply', () => {
    const traces = [
      item('thought', 'reasoning'),
      item('read', 'tool'),
      item('compact', 'compaction'),
      item('edit', 'tool'),
    ];
    const grouped = groupWork(
      [...traces, item('reply', 'assistant', { state: 'running', text: '完成' })],
      true,
    );
    expect(grouped).toHaveLength(2);
    expect(grouped[0]).toMatchObject({ kind: 'work', id: 'thought', items: traces });
    expect(grouped[1].kind).toBe('assistant');
  });

  it('ignores empty assistant messages', () => {
    const traces = [
      item('thought', 'reasoning'),
      item('empty', 'assistant', { text: ' \n ' }),
      item('edit', 'tool'),
    ];
    expect(runs(traces)).toHaveLength(1);
  });

  it('marks only the newest run continuing, and only while the thread runs', () => {
    const traces = [
      item('a', 'tool'),
      item('reply', 'assistant', { text: 'Update' }),
      item('b', 'tool'),
    ];
    expect(runs(traces).map((run) => run.continuing)).toEqual([false, true]);
    expect(runs(traces, false).map((run) => run.continuing)).toEqual([false, false]);
    expect(runs(traces.slice(0, 2)).map((run) => run.continuing)).toEqual([false]);
  });

  it('never absorbs messages, approval prompts, or errors into the trace', () => {
    const items = [
      item('a', 'reasoning'),
      item('approval', 'approval', { state: 'pending' }),
      item('b', 'tool'),
      item('error', 'error'),
      item('reply', 'assistant', { text: 'Update' }),
      item('c', 'reasoning'),
      item('user', 'user'),
      item('d', 'tool'),
    ];
    const grouped = groupWork(items, true);
    expect(grouped.map((entry) => entry.id)).toEqual(items.map((entry) => entry.id));
  });
});
