import { DatabaseSync } from 'node:sqlite';
import { join } from 'node:path';

export function seedLongTranscript(id) {
  const text =
    'Measured **rendering** with `code`, [a file](README.md), and a list.\n\n- First result\n- Second result\n\n'.repeat(
      12,
    );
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
          text: kind === 'user' ? `Inspect result ${turn}` : text,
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
    db.prepare("UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='events'").run(seq);
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}
