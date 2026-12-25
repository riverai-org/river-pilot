import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { RunningCalls } from '../src/hooks';
import { RunningWork, runningCalls } from '../src/RunningWork';
import { workingLabel } from '../src/ThreadIndicator';
import { RunBlock } from '../src/Trace';
import type { Item, Thread } from '../src/types';

const tool = (id: string, description: string, state: Item['state'] = 'running'): Item => ({
  id,
  threadId: 'thread',
  kind: 'tool',
  state,
  text: '',
  tool: { name: 'bash', arguments: { command: 'cargo test', description } },
});
const thread = (runningTools: string[]) =>
  ({ id: 'thread', title: 'Thread', status: 'running', runningTools }) as Thread;

describe('Running tool calls', () => {
  it('lists only calls the session reports as running, in call order', () => {
    const items = [tool('build', 'Build'), tool('done', 'Done', 'complete'), tool('test', 'Test')];
    expect(runningCalls(thread(['test', 'build']), items).map((item) => item.id)).toEqual([
      'build',
      'test',
    ]);
  });

  it('counts running calls in the timing line and hides when none run', () => {
    const render = (running: string[]) =>
      renderToStaticMarkup(
        createElement(RunningWork, {
          thread: thread(running),
          items: [tool('build', 'Build'), tool('test', 'Test')],
          scroller: { current: null },
          fail: () => {},
          showItem: () => {},
        }),
      );
    expect(render(['build', 'test'])).toContain('2 tools running');
    expect(render(['build'])).toContain('1 tool running');
    expect(render([])).toBe('');
    const waiting = renderToStaticMarkup(
      createElement(RunningWork, {
        thread: { ...thread(['build', 'test']), waitingOnTools: true },
        items: [tool('build', 'Build'), tool('test', 'Test')],
        scroller: { current: null },
        fail: () => {},
        showItem: () => {},
      }),
    );
    expect(waiting).toContain('Waiting on 2 tools');
    expect(waiting).not.toContain('tools running');
  });

  it('offers Stop on a running cell only while its session runs it', () => {
    const render = (running: string[]) =>
      renderToStaticMarkup(
        createElement(
          RunningCalls.Provider,
          { value: { running: new Set(running), stop: async () => {} } },
          createElement(RunBlock, { item: tool('build', 'Validate checks') }),
        ),
      );
    expect(render(['build'])).toContain('aria-label="Stop Validate checks"');
    expect(render([])).not.toContain('call-stop');
  });

  it('says what the turn waits on when only tools are running', () => {
    expect(workingLabel({ runningTools: ['a', 'b'], waitingOnTools: true })).toBe(
      'Waiting on 2 tools',
    );
    expect(workingLabel({ runningTools: ['a'], waitingOnTools: true })).toBe('Waiting on 1 tool');
    expect(workingLabel({ runningTools: ['a'], waitingOnTools: false })).toBe('Working');
    expect(workingLabel({})).toBe('Working');
  });
});
