import { DatabaseSync } from 'node:sqlite';
import { join } from 'node:path';

/**
 * Appends one finished turn of `tools` tool calls after the thread's items, so
 * its newest pages fold into one work block.
 */
export function seedBusyTurn(id, tools) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    let { seq } = db.prepare('SELECT max(seq) + 1 AS seq FROM items').get();
    const insert = db.prepare('INSERT INTO items(thread_id,id,body,seq) VALUES(?,?,?,?)');
    const at = (index) => new Date(1800000000000 + index * 1000).toISOString();
    const kinds = ['user', ...Array(tools).fill('tool'), 'assistant'];
    for (const [index, kind] of kinds.entries()) {
      const item = {
        id: `busy-${index}`,
        threadId: id,
        kind,
        state: 'complete',
        text:
          kind === 'user'
            ? 'Watch the fleet'
            : kind === 'assistant'
              ? 'The fleet is quiet.'
              : `printf check-${index}`,
        at: at(index),
        doneAt: at(index),
        ...(kind === 'tool'
          ? {
              tool: {
                name: 'bash',
                arguments: { command: `printf check-${index}`, description: 'Check the fleet' },
                output: `check-${index}`,
              },
            }
          : {}),
      };
      insert.run(id, item.id, JSON.stringify(item), seq++);
    }
    db.prepare("UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='events'").run(seq);
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

/**
 * Seeds 200 finished turns whose tool outputs repeat a short Markdown block
 * 12 times and whose replies repeat it `repeat` times.
 */
export function seedLongTranscript(id, repeat = 12) {
  const block =
    'Measured **rendering** with `code`, [a file](README.md), and a list.\n\n- First result\n- Second result\n\n';
  const text = block.repeat(12);
  const reply = block.repeat(repeat);
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    const insert = db.prepare('INSERT INTO items(thread_id,id,body,seq) VALUES(?,?,?,?)');
    let seq = 10000;
    for (let turn = 0; turn < 200; turn++) {
      for (const [index, kind] of [
        'user',
        'reasoning',
        ...Array(9).fill('tool'),
        'assistant',
      ].entries()) {
        const item = {
          id: `history-${turn}-${index}`,
          threadId: id,
          kind,
          state: 'complete',
          text: kind === 'user' ? `Inspect result ${turn}` : kind === 'assistant' ? reply : text,
          at: new Date(1700000000000 + turn * 10000).toISOString(),
          doneAt: new Date(1700000001000 + turn * 10000).toISOString(),
          ...(kind === 'tool'
            ? {
                tool: {
                  name: 'bash',
                  arguments: { command: 'printf result', description: 'Measure rendering' },
                  output: text,
                },
              }
            : {}),
        };
        insert.run(id, item.id, JSON.stringify(item), seq++);
      }
    }
    // Written behind the change log's back: the thread's next read folds its rows again.
    db.prepare('DELETE FROM turns WHERE thread_id=?').run(id);
    db.prepare('DELETE FROM turns_through WHERE thread_id=?').run(id);
    db.prepare("UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='events'").run(seq);
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

/**
 * Seeds a coordinator's history: `turns` turns of 40 items each, a prompt,
 * 38 items of reasoning and tool calls, and a short reply, so a page of 100 items folds into about three rows. The
 * thread's turn rows are dropped, so its next read folds them again.
 */
export function seedChiefTranscript(id, label, turns = 80) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    const insert = db.prepare('INSERT INTO items(thread_id,id,body,seq) VALUES(?,?,?,?)');
    let { seq } = db.prepare('SELECT coalesce(max(seq),0) + 1 AS seq FROM items').get();
    for (let turn = 0; turn < turns; turn++) {
      const at = (index) => new Date(1700000000000 + (turn * 40 + index) * 1000).toISOString();
      const items = [
        { kind: 'user', text: `${label} prompt ${turn}`, message: { type: 'text' } },
        ...Array.from({ length: 38 }, (_, index) =>
          index % 4 === 0
            ? { kind: 'reasoning', text: `Checking worker ${index}` }
            : {
                kind: 'tool',
                text: '',
                tool: {
                  name: 'bash',
                  arguments: {
                    command: `printf ${label}-${turn}-${index}`,
                    description: 'Check',
                  },
                  output: `${label}-${turn}-${index}`,
                },
              },
        ),
        {
          kind: 'assistant',
          text: `${label} reply ${turn}: the workers are on track and nothing needs you.`,
          reply: true,
        },
      ];
      for (const [index, item] of items.entries()) {
        const body = {
          id: `${label}-${turn}-${index}`,
          threadId: id,
          state: 'complete',
          at: at(index),
          doneAt: at(index),
          ...item,
        };
        if (body.message?.type === 'text') body.message.text = body.text;
        insert.run(id, body.id, JSON.stringify(body), seq++);
      }
    }
    db.prepare('DELETE FROM turns WHERE thread_id=?').run(id);
    db.prepare('DELETE FROM turns_through WHERE thread_id=?').run(id);
    db.prepare("UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='events'").run(seq);
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}
