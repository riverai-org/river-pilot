import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import {
  EditGroup,
  Reasoning,
  RunBlock,
  ToolLine,
  ToolGroup,
  duration,
  formatDuration,
  groupTrace,
  programs,
  toolLabel,
  viewedImage,
} from '../src/Trace';
import type { Item } from '../src/types';
import { OpenThread, ThreadTitles } from '../src/hooks';

describe('River Pilot tool summaries', () => {
  const render = (name: string, argumentsValue: unknown) => {
    const html = renderToStaticMarkup(
      createElement(ToolLine, {
        item: {
          id: 'call',
          threadId: 'thread',
          kind: 'tool',
          state: 'running',
          text: '',
          tool: { name, arguments: argumentsValue, output: 'Full tool result' },
        },
      }),
    );
    return { html, summary: html.match(/<summary[^>]*>(.*?)<\/summary>/s)![1] };
  };

  it.each(['pending', 'running', 'complete'] as const)(
    'uses the planning tense for a %s plan call',
    (state) => {
      const item: Item = {
        id: 'plan',
        threadId: 'thread',
        kind: 'tool',
        state,
        text: '',
        tool: { name: 'create_plan', arguments: '{"name":"Remote executor"' },
      };
      const html = renderToStaticMarkup(createElement(ToolLine, { item }));
      const verb = state === 'complete' ? 'Planned' : 'Planning';
      expect(html.match(/<summary[^>]*>(.*?)<\/summary>/s)![1]).toContain(`>${verb}</span>`);
      expect(html.includes('shimmer')).toBe(state !== 'complete');
      expect(toolLabel(item, {})).toBe(`${verb} Remote executor`);
    },
  );

  it.each([
    ['search', 'Searching', 'Searched'],
    ['web_search', 'Searching the web for', 'Searched the web for'],
    ['read_file', 'Reading', 'Read'],
    ['edit_file', 'Editing', 'Edited'],
    ['write_file', 'Writing', 'Wrote'],
    ['view_image', 'Reading', 'Read'],
    ['skill_use', 'Loading skill', 'Loaded skill'],
    ['read_thread', 'Reading', 'Read'],
    ['read_activity', 'Reading activity', 'Read activity'],
    ['read_providers', 'Reading usage limits', 'Read usage limits'],
    ['create_plan', 'Planning', 'Planned'],
    ['delegate', 'Delegating', 'Delegated'],
    ['update_plan', 'Updating', 'Updated'],
    ['scratchpad', 'Updating scratchpad', 'Updated scratchpad'],
    ['record_milestone', 'Recording', 'Recorded'],
    ['attach_pr', 'Attaching', 'Attached'],
    ['detach_pr', 'Detaching', 'Detached'],
    ['pr_status', 'Checking', 'Checked'],
    ['watch_pr', 'Watching', 'Watched'],
    ['pr_check_log', 'Reading log', 'Read log'],
    ['merge_pr', 'Merging', 'Merged'],
    ['commit', 'Committing', 'Committed'],
  ])('keeps the %s verb and shimmer in sync with its own call state', (name, active, done) => {
    for (const state of ['pending', 'running', 'complete', 'resolved'] as const) {
      const item: Item = {
        id: 'call',
        threadId: 'thread',
        kind: 'tool',
        state,
        text: '',
        tool: {
          name,
          arguments: { path: 'src/a.ts', url: 'https://github.com/source/project/pull/1' },
        },
      };
      const running = state === 'pending' || state === 'running';
      const verb = running ? active : done;
      const html = renderToStaticMarkup(createElement(ToolLine, { item }));
      expect(html).toContain(`>${verb}</span>`);
      expect(html.includes('shimmer')).toBe(running);
      expect(html).toContain(`aria-busy="${running}"`);
      expect(toolLabel(item, {})).toMatch(new RegExp(`^${verb}( |$)`));
    }
  });

  it('uses structured titles rather than JSON or prompts, including streamed arguments', () => {
    const payload = {
      op: 'spawn',
      title: '缓存构建',
      cwd: '/workspace/project',
      prompt: 'Full delegated instructions',
    };
    for (const value of [payload, JSON.stringify(payload), '{"op":"spawn","title":"缓存构建']) {
      const { html, summary } = render('warp', value);
      expect(summary).toContain('Start thread');
      expect(summary).toContain('缓存构建');
      expect(summary).toContain('class="tool-subject"');
      expect(summary).not.toContain('<code');
      expect(summary).not.toContain('Full delegated instructions');
      expect(summary).not.toContain('&quot;op&quot;');
      expect(html).toContain('Full tool result');
    }
    expect(render('warp', payload).html).toContain(payload.prompt);
  });

  it.each(['running', 'complete'] as const)(
    'names wait targets with thread chips when %s',
    (state) => {
      for (const argumentsValue of [
        { op: 'wait', threads: ['child', 'child', 'peer', 'missing', 42] },
        JSON.stringify({ op: 'wait', threads: ['child', 'peer', 'missing'] }),
      ]) {
        const html = renderToStaticMarkup(
          createElement(
            OpenThread.Provider,
            { value: vi.fn() },
            createElement(
              ThreadTitles.Provider,
              { value: { child: '修复启动', peer: 'Review' } },
              createElement(ToolLine, {
                item: {
                  id: 'wait',
                  threadId: 'parent',
                  kind: 'tool',
                  state,
                  text: '',
                  tool: { name: 'warp', arguments: argumentsValue },
                },
              }),
            ),
          ),
        );
        const summary = html.match(/<summary[^>]*>(.*?)<\/summary>/s)![1];
        expect(summary).toContain(state === 'running' ? 'Waiting on' : 'Waited on');
        expect(summary.match(/class="message-reference"/g)).toHaveLength(3);
        expect(summary).toContain('>修复启动</button>');
        expect(summary).toContain('>Review</button>');
        expect(summary).toContain('disabled="" title="Unavailable thread: missing"');
      }
    },
  );

  it.each([
    ['list', 'List warps'],
    ['create', 'Create warp'],
    ['dissolve', 'Dissolve warp'],
    ['assign', 'Move thread'],
    ['send', 'Send to thread'],
    ['wait', 'Wait for threads'],
    ['finish', 'Accept thread result'],
    ['report', 'Report to thread'],
  ])('labels the %s warp operation without displaying raw IDs', (op, label) => {
    const { html, summary } = render('warp', {
      op,
      thread: 'opaque-thread-id',
      text: 'Full message',
    });
    expect(summary).toContain(label);
    expect(summary).not.toContain('opaque-thread-id');
    expect(html).toContain('opaque-thread-id');
  });

  it.each([
    ['ask_question', { questions: [{ question: 'Which workspace?' }] }, 'Ask'],
    [
      'ask_question',
      { questions: [{ question: 'Which workspace?' }, { question: 'Which checks?' }] },
      '2 questions',
    ],
    ['sleep_thread', { reminder: 'Review changes', until: '2026-10-01T09:00:00Z' }, 'Set reminder'],
    ['wake_thread', {}, 'Cancel reminder'],
    ['scratchpad', { text: 'waiting on CI', revision: 2 }, 'Updating scratchpad'],
    ['create_worktree', { branch: 'river-pilot/change' }, 'Create worktree'],
    ['switch_workspace', { cwd: '/workspace/project' }, 'Switch workspace'],
    ['worktrees', {}, 'List worktrees'],
    ['read_activity', { from: 'start', to: 'end' }, 'Reading activity'],
    ['read_providers', { view: 'models' }, 'Reading available models'],
    ['ui', { action: 'open_document', document: 'src/app.ts' }, 'Open document'],
    ['ui', { action: 'set_title', title: 'New title' }, 'Rename thread'],
  ])('summarizes %s using its structured operation', (name, argumentsValue, label) => {
    expect(render(name, argumentsValue).summary).toContain(label);
  });

  it('keeps malformed and unknown tool payloads out of the collapsed summary', () => {
    for (const value of ['{', 'raw payload', { nested: { prompt: 'Full prompt' } }]) {
      const { summary } = render('future_tool', value);
      expect(summary).toContain('future_tool');
      expect(summary).not.toContain('tool-subject');
    }
    expect(render('warp', '{').summary).toContain('Manage warp');
  });
});

describe('programs', () => {
  it('lists each program a shell line runs, once, in order', () => {
    expect(programs('cd /tmp && rg -n foo src | head -5; echo done')).toEqual([
      'cd',
      'rg',
      'head',
      'echo',
    ]);
    expect(programs("FOO=1 python3 - <<'PY'\nimport x\nPY\nls")).toEqual(['python3', 'ls']);
    expect(programs('kubectl get pods || kubectl get nodes')).toEqual(['kubectl']);
  });
});

const message = (id: string, kind: Item['kind'] = 'user'): Item => ({
  id,
  threadId: 'thread',
  kind,
  text: id,
  state: 'complete',
});
const tool = (id: string, name: string, path: string): Item => ({
  ...message(id, 'tool'),
  tool: { name, arguments: { path }, output: 'result' },
});

it.each(['pending', 'running', 'complete'] as const)(
  'animates block headlines only while %s',
  (state) => {
    const read = { ...tool('read', 'read_file', 'src/a.ts'), state };
    const edit = { ...tool('edit', 'edit_file', 'src/a.ts'), state };
    const thought = { ...message('thought', 'reasoning'), state };
    const command = {
      ...tool('command', 'bash', ''),
      state,
      tool: { name: 'bash', arguments: { command: 'npm run check' }, output: 'output' },
    };
    const entries = [
      createElement(Reasoning, { items: [thought] }),
      createElement(EditGroup, { items: [tool('settled', 'write_file', 'b.ts'), edit] }),
      createElement(ToolGroup, { items: [tool('settled', 'read_file', 'b.ts'), read] }),
      createElement(ToolLine, { item: read }),
      createElement(RunBlock, { item: command }),
    ];
    for (const entry of entries) {
      const html = renderToStaticMarkup(entry);
      expect(html.includes('shimmer')).toBe(state !== 'complete');
      expect(html).toContain(`aria-busy="${state !== 'complete'}"`);
      expect(html).not.toContain('>Working<');
      if (state !== 'complete') {
        expect(html).toMatch(/<(summary|button)[^>]*>.*?<span class="(?:run-title )?shimmer">/);
      }
    }
  },
);

describe('elapsed time', () => {
  it.each(['pending', 'running', 'complete'] as const)(
    'shows no ticker before one second while %s',
    (state) => {
      const start = Date.parse('2026-01-01T00:00:00Z');
      const clock = vi.spyOn(Date, 'now');
      try {
        for (const milliseconds of [0, 999, 1000, 2000]) {
          clock.mockReturnValue(start + milliseconds);
          const item = {
            ...tool('timer', 'bash', ''),
            state,
            at: new Date(start).toISOString(),
            ...(state === 'complete'
              ? { doneAt: new Date(start + milliseconds).toISOString() }
              : {}),
          };
          const html = renderToStaticMarkup(createElement(RunBlock, { item }));
          expect(html.includes('trace-time')).toBe(milliseconds >= 1000);
          if (milliseconds >= 1000) expect(html).toContain(`>${milliseconds / 1000}s</span>`);
        }
      } finally {
        clock.mockRestore();
      }
    },
  );

  it.each(['pending', 'running', 'complete'] as const)(
    'omits reading and exploration timers while %s, even for slow calls',
    (state) => {
      const timed = (item: Item): Item => ({
        ...item,
        state,
        at: '2026-01-01T00:00:00Z',
        ...(state === 'complete' ? { doneAt: '2026-01-01T00:02:00Z' } : {}),
      });
      const read = timed(tool('read', 'read_file', 'src/a.ts'));
      const command = timed({
        ...tool('search', 'bash', ''),
        tool: { name: 'bash', arguments: { command: 'rg needle src' } },
      });
      for (const entry of [
        createElement(ToolLine, { item: read }),
        createElement(ToolLine, { item: read, nested: true }),
        createElement(ToolLine, { item: command }),
        createElement(ToolLine, { item: command, nested: true }),
        createElement(ToolGroup, { items: [read, command] }),
      ])
        expect(renderToStaticMarkup(entry)).not.toContain('trace-time');
    },
  );

  it.each([
    [0, ''],
    [200, ''],
    [999, ''],
    [1999, '1s'],
    [2000, '2s'],
    [59999, '59s'],
    [60000, '1m'],
    [62000, '1m2s'],
    [3599999, '59m59s'],
    [3600000, '1h'],
    [3842000, '1h4m'],
    [86400000, '1d'],
    [90000000, '1d1h'],
  ] as const)('formats %i ms as %s', (milliseconds, expected) => {
    expect(formatDuration(milliseconds)).toBe(expected);
  });

  it.each(['pending', 'running'] as const)(
    'counts elapsed time while %s and freezes at completion',
    (state) => {
      const start = Date.parse('2026-01-01T00:00:00Z');
      const item = { ...tool('timer', 'bash', ''), at: new Date(start).toISOString(), state };
      expect(duration([item], start + 2000)).toBe('2s');
      expect(duration([item], start + 62000)).toBe('1m2s');
      const done = {
        ...item,
        state: 'complete' as const,
        doneAt: new Date(start + 2300).toISOString(),
      };
      expect(duration([done], start + 62000)).toBe('2s');
      expect(duration([done], start + 3842000)).toBe('2s');
    },
  );

  it('hides subsecond durations and rejects unknown or invalid timing', () => {
    const item = {
      ...tool('timer', 'bash', ''),
      at: '2026-01-01T00:00:00Z',
      doneAt: '2026-01-01T00:00:00.100Z',
    };
    expect(duration([item], Date.now())).toBe('');
    for (const invalid of [
      { ...item, at: undefined },
      { ...item, at: 'invalid' },
      { ...item, doneAt: undefined },
      { ...item, doneAt: 'invalid' },
      { ...item, doneAt: '2025-12-31T23:59:59Z' },
    ]) {
      expect(duration([invalid], Date.now())).toBe('');
    }
  });

  it.each(['bash', 'shell', 'edit_file', 'write_file', 'commit', 'pr_status'])(
    'shows completed %s call durations',
    (name) => {
      const item = {
        ...tool('timer', name, 'src/a.ts'),
        at: '2026-01-01T00:00:00Z',
        doneAt: '2026-01-01T00:01:02Z',
      };
      const entries = [
        createElement(ToolLine, { item }),
        createElement(ToolLine, { item, nested: true }),
      ];
      for (const entry of entries) {
        const html = renderToStaticMarkup(entry);
        expect(html).toMatch(/class="trace-time"[^>]*>1m2s<\/span>/);
      }
    },
  );
});

describe('streamed command arguments', () => {
  const render = (argumentsValue: unknown) =>
    renderToStaticMarkup(
      createElement(RunBlock, {
        item: {
          ...message('stream', 'tool'),
          state: 'running',
          tool: { name: 'bash', arguments: argumentsValue },
        },
      }),
    );

  it.each(['', '{', '{"command":', '{"command":"', { command: ' ', description: '\n' }])(
    'keeps an empty or incomplete command visibly generating: %j',
    (value) => {
      expect(render(value)).toContain('<span class="run-title shimmer">Generating command…</span>');
    },
  );

  it('renders every partial prefix without waiting for the closing JSON', () => {
    const value = JSON.stringify({
      command: 'printf "你好\\n"\nprintf done',
      description: '检查结果',
    });
    for (let end = 0; end <= value.length; end++) {
      expect(render(value.slice(0, end))).toMatch(/class="run-title shimmer">[^<]+<\/span>/);
    }
    expect(render('{"command":"printf first')).toContain('>printf first</span>');
    expect(render('{"description":"检查结')).toContain('>检查结</span>');
    expect(render('{"command":"printf first\\nnext')).toContain('>printf first next</span>');
  });

  it('retains completed fields while later fields are incomplete', () => {
    expect(render('{"description":"Check files","command":"printf')).toContain(
      '>Check files</span>',
    );
    const html = renderToStaticMarkup(
      createElement(ToolLine, {
        item: {
          ...message('write', 'tool'),
          state: 'running',
          tool: {
            name: 'write_file',
            arguments: '{"path":"docs/说明.md","content":"still streaming',
          },
        },
      }),
    );
    expect(html).toContain('说明.md');
    expect(html).toContain('still streaming');
  });
});

describe('edit traces', () => {
  it('groups only consecutive edits and keeps intervening activity in order', () => {
    const first = message('first');
    const edit = tool('edit', 'edit_file', 'src/a.ts');
    const thought = message('thought', 'reasoning');
    const read = tool('read', 'read_file', 'src/a.ts');
    const write = tool('write', 'write_file', 'src/b.ts');
    const reply = message('reply', 'assistant');
    const second = message('second');
    const next = tool('next', 'edit_file', 'src/a.ts');
    expect(groupTrace([first, edit, thought, read, write, reply, second, next])).toEqual([
      first,
      { kind: 'edits', items: [edit] },
      { kind: 'thoughts', items: [thought] },
      read,
      { kind: 'edits', items: [write] },
      reply,
      second,
      { kind: 'edits', items: [next] },
    ]);
  });

  it('groups structured searches with file reads and shows the query', () => {
    const search: Item = {
      ...message('search', 'tool'),
      tool: { name: 'search', arguments: { query: 'fn main', paths: ['src'] } },
    };
    const read = tool('read', 'read_file', 'src/main.rs');
    expect(groupTrace([search, read])).toEqual([{ kind: 'exploration', items: [search, read] }]);
    const html = renderToStaticMarkup(createElement(ToolLine, { item: search }));
    expect(html).toContain('Searched');
    expect(html).toContain('fn main');
    expect(html).toContain('title="src"');
  });

  it('groups a viewed image with the reads around it, folded until expanded', () => {
    const read = tool('read', 'read_file', 'src/a.ts');
    const viewed: Item = {
      ...tool('view', 'view_image', 'out/chart.png'),
      tool: {
        name: 'view_image',
        arguments: { path: 'out/chart.png' },
        output: 'Image /repo/out/chart.png attached to the next message.',
      },
    };
    expect(groupTrace([read, viewed, read])).toEqual([
      { kind: 'exploration', items: [read, viewed, read] },
    ]);
    const html = renderToStaticMarkup(createElement(ToolLine, { item: viewed }));
    expect(html).toContain('>Read</span>');
    expect(html).toContain('chart.png');
    expect(html).not.toContain('tool-image');

    // A record from before River Pilot kept copies names the image but has no file
    // to show: the source may hold anything by now.
    expect(viewedImage(viewed)).toEqual({ name: 'chart.png' });
    // River Pilot's own copy of what the model saw wins over the source path, which
    // may have been overwritten or deleted since; the label keeps the name
    // the agent asked for.
    const kept: Item = {
      ...viewed,
      attachments: [
        { path: '/data/captures/thread/view.png', name: 'view.png', mediaType: 'image/png' },
      ],
    };
    expect(viewedImage(kept)).toEqual({
      path: '/data/captures/thread/view.png',
      name: 'chart.png',
    });
    for (const [state, output] of [
      ['running', undefined],
      ['complete', 'unsupported image type Some("svg")'],
      ['complete', 'Image relative/chart.png attached to the next message.'],
    ] as const)
      expect(viewedImage({ ...viewed, state, tool: { ...viewed.tool!, output } })).toBeUndefined();
    expect(viewedImage(read)).toBeUndefined();
  });

  it('keeps exploration groups separate from edits', () => {
    const reads = [tool('a', 'read_file', 'a.ts'), tool('b', 'read_file', 'b.ts')];
    const edit = tool('c', 'edit_file', 'a.ts');
    expect(groupTrace([...reads, edit, ...reads])).toEqual([
      { kind: 'exploration', items: reads },
      { kind: 'edits', items: [edit] },
      { kind: 'exploration', items: reads },
    ]);
    expect(groupTrace([])).toEqual([]);
  });

  it('counts full paths, not repeated calls or shared basenames, and retains outputs', () => {
    const items = [
      tool('a', 'edit_file', 'src/index.ts'),
      tool('b', 'edit_file', 'src/index.ts'),
      tool('c', 'write_file', 'tests/index.ts'),
    ];
    const html = renderToStaticMarkup(createElement(EditGroup, { items }));
    expect(html).toContain('2 files');
    expect(html.match(/tool-line nested/g)).toHaveLength(3);
    expect(html.match(/<pre>result<\/pre>/g)).toHaveLength(3);
    expect(html).not.toContain('shimmer');
    // The group opens with each edit_file call's diff in view; a written file stays one line.
    const open = [...html.matchAll(/<details([^>]*)>/g)]
      .filter(([, attributes]) => attributes.includes(' open=""'))
      .map(([, attributes]) => /data-call-id="(\w+)"/.exec(attributes)?.[1] ?? 'group');
    expect(open).toEqual(['group', 'a', 'b']);
    const single = renderToStaticMarkup(createElement(EditGroup, { items: items.slice(0, 2) }));
    expect(single).toContain('1 file');
  });

  it('names the threads a wait waits on by their titles', () => {
    const wait: Item = {
      ...message('w', 'tool'),
      state: 'running',
      tool: { name: 'warp', arguments: { op: 'wait', threads: ['t1', 't2', 't1'] } },
    };
    expect(toolLabel(wait, { t1: 'Alpha', t2: 'Beta' })).toBe('Waiting on Alpha, Beta');
  });

  it('names every file of an edit call that lists several edits', () => {
    const edit = (id: string, value: unknown): Item => ({
      ...message(id, 'tool'),
      tool: { name: 'edit_file', arguments: value, output: 'result' },
    });
    const single = edit('a', '{"path":"src/a.ts","old_string":"x","new_string":"y"}');
    const multi = edit('b', {
      path: 'src/a.ts',
      old_string: 'x',
      new_string: 'y',
      edits: [
        { path: 'src/b.ts', old_string: 'p', new_string: 'q' },
        { path: 'src/a.ts', old_string: 'y', new_string: 'z' },
      ],
    });
    expect(toolLabel(single, {})).toBe('Edited a.ts');
    expect(toolLabel(multi, {})).toBe('Edited 2 files');
    expect(toolLabel(edit('c', { edits: [{ path: 'src/c.ts' }] }), {})).toBe('Edited c.ts');
    const html = renderToStaticMarkup(createElement(EditGroup, { items: [single, multi] }));
    expect(html).toContain('2 files');
    expect(html).toContain('src/b.ts');
  });

  it('shows Editing only while an edit runs, then settles independently of the turn', () => {
    const items = [
      { ...tool('a', 'edit_file', 'src/active.ts'), state: 'running' as const },
      tool('b', 'write_file', 'src/last.ts'),
    ];
    const active = renderToStaticMarkup(createElement(EditGroup, { items }));
    expect(active).toContain('class="shimmer">Editing');
    expect(active).toContain('class="edit-filename" title="src/active.ts">active.ts');
    const settled = renderToStaticMarkup(
      createElement(EditGroup, {
        items: items.map((item) => ({ ...item, state: 'complete' as const })),
      }),
    );
    expect(settled).toContain('Edited');
    expect(settled).not.toContain('edit-filename');
    expect(settled).not.toContain('shimmer');
  });
});

describe('reasoning', () => {
  it('coalesces adjacent thoughts across empty replies without changing stored items', () => {
    const a = message('a', 'reasoning');
    const b = { ...message('b', 'reasoning'), state: 'running' as const };
    const empty = { ...message('empty', 'assistant'), text: ' \n\t' };
    const input = [a, empty, b];
    expect(groupTrace(input)).toEqual([{ kind: 'thoughts', items: [a, b] }]);
    expect(input).toHaveLength(3);
    expect(groupTrace([empty, { ...empty, state: 'running' }])).toEqual([]);
    const html = renderToStaticMarkup(createElement(Reasoning, { items: [a, b] }));
    expect(html).toContain('Thinking');
    expect(html.match(/<summary>/g)).toHaveLength(1);
  });

  it.each(['assistant', 'user', 'tool', 'approval', 'error', 'compaction'] as const)(
    'ends a thought group at visible %s activity',
    (kind) => {
      const a = message('a', 'reasoning');
      const boundary = message('boundary', kind);
      const b = message('b', 'reasoning');
      expect(groupTrace([a, boundary, b])).toEqual([
        { kind: 'thoughts', items: [a] },
        boundary,
        { kind: 'thoughts', items: [b] },
      ]);
    },
  );

  it('sums reasoning time without counting pauses or inventing missing timestamps', () => {
    const a = {
      ...message('a', 'reasoning'),
      at: '2026-01-01T00:00:00Z',
      doneAt: '2026-01-01T00:00:14Z',
    };
    const b = {
      ...message('b', 'reasoning'),
      at: '2026-01-01T00:01:00Z',
      state: 'running' as const,
    };
    const now = Date.parse('2026-01-01T00:01:13Z');
    expect(duration([a, b, message('unknown', 'reasoning')], now)).toBe('27s');
    expect(duration([{ ...b, state: 'complete' }], now)).toBe('');
    expect(duration([{ ...a, doneAt: '2026-01-01T00:01:14Z' }], now)).toBe('1m14s');
    expect(duration([{ ...a, doneAt: '2026-01-01T02:01:14Z' }], now)).toBe('2h1m');
  });

  it.each(['running', 'complete'] as const)('starts collapsed when %s', (state) => {
    const item = { ...message('Private reasoning text', 'reasoning'), state };
    const html = renderToStaticMarkup(createElement(Reasoning, { items: [item] }));
    expect(html).not.toContain(' open=');
    expect(html).not.toContain(item.text);
    expect(html).toContain(state === 'running' ? 'Thinking' : 'Thought');
  });
});

it.each(['running', 'complete'] as const)('keeps empty %s reasoning expandable', (state) => {
  const item = { ...message('', 'reasoning'), state };
  const html = renderToStaticMarkup(createElement(Reasoning, { items: [item] }));
  expect(html).toContain('<details');
  expect(html).toContain('<summary>');
  expect(html).not.toContain(' open=');
});

describe('terminal output', () => {
  it.each([
    ['\u001b[1m\u001b[32m3 passed\u001b[0m', '3 passed'],
    ['\u001b]8;;https://example.com\u0007docs\u001b]8;;\u0007', 'docs'],
    ['\u001b[2K進捗 ✓\nnext line', '進捗 ✓\nnext line'],
  ])('strips terminal controls from standalone and nested tool output', (output, plain) => {
    const item = {
      ...tool('ansi', 'bash', ''),
      tool: { name: 'bash', arguments: { command: 'check' }, output },
    };
    for (const html of [
      renderToStaticMarkup(createElement(RunBlock, { item })),
      renderToStaticMarkup(createElement(ToolLine, { item, nested: true })),
    ]) {
      expect(html).toContain(plain);
      expect(html).not.toContain('\u001b');
    }
    expect(item.tool.output).toBe(output);
  });

  it('coalesces adjacent writes and edits, but not across a command', () => {
    const a = tool('a', 'write_file', 'a.ts');
    const b = tool('b', 'edit_file', 'b.ts');
    const command = tool('command', 'bash', '');
    const c = tool('c', 'edit_file', 'c.ts');
    expect(groupTrace([a, b, command, c])).toEqual([
      { kind: 'edits', items: [a, b] },
      command,
      { kind: 'edits', items: [c] },
    ]);
  });

  it('renders update_brief partial edits as inline diffs instead of raw JSON', () => {
    const item: Item = {
      ...message('brief-edit', 'tool'),
      state: 'complete',
      tool: {
        name: 'update_brief',
        arguments: {
          id: 'brief-1',
          revision: 2,
          edits: [{ old_string: 'p50: 12 ms', new_string: 'p50: 9 ms' }],
        },
        output: '{"id":"brief-1","revision":3}',
      },
    };
    const html = renderToStaticMarkup(createElement(ToolLine, { item, reveal: true }));
    expect(html).toContain('Revised');
    expect(html).toContain('inline-diff');
    expect(html).toContain('p50: 12 ms');
    expect(html).toContain('p50: 9 ms');
    expect(html).not.toContain('<span>edits</span>');
    expect(html).toContain('<span>revision</span>');

    const fullReplace: Item = {
      ...message('brief-text', 'tool'),
      state: 'complete',
      tool: {
        name: 'update_brief',
        arguments: { id: 'brief-1', revision: 3, text: '# Full body' },
      },
    };
    const textHtml = renderToStaticMarkup(
      createElement(ToolLine, { item: fullReplace, reveal: true }),
    );
    expect(textHtml).not.toContain('inline-diff');
    expect(textHtml).toContain('<span>text</span>');
    expect(textHtml).toContain('# Full body');
  });
});
