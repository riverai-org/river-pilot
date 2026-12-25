import { describe, expect, it } from 'vitest';
import { fromTurns, type TurnEntry } from '../src/transcriptView';
import type { Item } from '../src/types';
import { userMessageText } from '../src/userMessage';

const prompt = { kind: 'user', id: 'p', seq: 1, text: 'Ask', state: 'complete' } as const;
const work: TurnEntry = {
  kind: 'work',
  id: 't1',
  seq: 2,
  through: 4,
  events: 3,
  startAt: '2026-11-16T10:00:00Z',
  endAt: '2026-11-16T10:02:00Z',
  unfinished: 0,
  lastTool: 'bash',
};
const reply = { kind: 'assistant', id: 'r', seq: 5, text: 'Cut', state: 'complete' } as const;
const streaming = { kind: 'assistant', id: 's', seq: 6, text: '', state: 'running' } as const;

describe('fromTurns', () => {
  it('shows each entry, a run of work as a closed span, and nothing still open', () => {
    const allow = { kind: 'approval', id: 'x', seq: 7, text: 'cut', state: 'pending' } as const;
    const rows = fromTurns('a', [prompt, work, reply, streaming, allow], []);
    expect(rows.map((row) => row.id)).toEqual(['p', 'collapsed-t1', 'r']);
    expect(rows[0]).toMatchObject({ threadId: 'a', text: 'Ask' });
    expect(rows[1]).toMatchObject({
      kind: 'collapsed',
      itemId: 't1',
      entries: [],
      events: 3,
      active: false,
      lastTool: 'bash',
    });
  });

  it('names the newest work by its last tool, since a row cannot say which held call that is', () => {
    const running: Item = {
      kind: 'tool',
      id: 'older',
      threadId: 'a',
      seq: 2,
      text: '',
      state: 'running',
      tool: { name: 'bash', arguments: { command: 'sleep 60' } },
    };
    const rows = fromTurns('a', [prompt, { ...work, unfinished: 1 }], [running], true);
    expect(rows[1]).toMatchObject({ kind: 'collapsed', lastTool: 'bash' });
    expect(rows[1]).not.toHaveProperty('lastCall');
  });

  it('joins hidden rows to the work they time without crossing a reply', () => {
    const hidden = (seq: number): TurnEntry => ({
      kind: 'work',
      id: `hidden-${seq}`,
      seq,
      through: seq + 63,
      events: 0,
      unfinished: 0,
      startAt: work.startAt,
      endAt: work.endAt,
    });
    const call = { ...work, events: 1, seq: 65, through: 128, startAt: null, endAt: null };
    const tail = { ...hidden(129), unfinished: 1, endAt: '2026-11-16T10:06:00Z' };
    const rows = fromTurns('a', [hidden(1), call, tail, { ...reply, seq: 193 }, hidden(194)], []);
    expect(rows).toMatchObject([
      {
        itemId: 'hidden-1',
        seqs: { seq: 1, through: 192 },
        events: 1,
        active: true,
        lastTool: 'bash',
        startAt: work.startAt,
        endAt: tail.endAt,
      },
      { id: reply.id },
      { events: 0, active: false },
    ]);
    const open: Item = { ...streaming, threadId: 'a', kind: 'reasoning', seq: 129 };
    expect(fromTurns('a', [hidden(1), hidden(65)], [open])).toMatchObject([
      { events: 0, active: true, seqs: { seq: 1, through: 129 } },
    ]);
  });

  it('checks the held text before folding invisible replies, including the live tail', () => {
    const blank = { ...reply, text: '\u2063', threadId: 'a' };
    const next = { ...work, id: 't2', seq: 6, through: 8, lastTool: 'read_file' };
    const tail = { ...blank, id: 'tail', seq: 9 };
    expect(fromTurns('a', [work, reply, next], [blank, tail], true)).toMatchObject([
      { events: 6, seqs: { seq: 2, through: 8 }, active: true, lastTool: 'read_file' },
    ]);
    const full = { ...blank, text: '👩‍💻' };
    expect(fromTurns('a', [work, blank, next], [full])).toMatchObject([
      { events: 3 },
      full,
      { events: 3 },
    ]);
  });

  it('keeps previews independently expandable at a page boundary after a blank reply', () => {
    const first = { ...work, rowSeq: 1, seq: 1, through: 63 };
    const second = { ...work, id: 't2', rowSeq: 65, seq: 65, through: 70 };
    expect(
      fromTurns('a', [first, { ...reply, seq: 64, text: '\u2063' }, second], []),
    ).toMatchObject([
      { itemId: first.id, seqs: { seq: 1, through: 63 } },
      { itemId: second.id, seqs: { seq: 65, through: 70 } },
    ]);
  });

  it('does not let hidden reasoning move a visible event into the next page', () => {
    const first = { ...work, rowSeq: 1, seq: 1, through: 64 };
    const hidden = { ...work, id: 'hidden', rowSeq: 65, seq: 65, through: 65, events: 0 };
    const second = { ...work, id: 't2', rowSeq: 65, seq: 67, through: 70 };
    const blank = { ...reply, seq: 66, text: '\u2063' };
    expect(fromTurns('a', [first, hidden, blank, second], [])).toMatchObject([
      { itemId: first.id, seqs: { seq: 1, through: 65 } },
      { itemId: second.id, seqs: { seq: 67, through: 70 } },
    ]);
  });

  it('does not infer that an entire reply is empty from a truncated prefix', () => {
    const cut = { ...reply, text: ' '.repeat(1024), textBytes: 1050 };
    expect(fromTurns('a', [cut], [])).toMatchObject([cut]);
  });

  it("takes the window's copy of an entry and adds held controls newer than the rows", () => {
    const whole: Item = { ...reply, threadId: 'a', text: 'Cut, then whole' };
    const asked: Item = {
      kind: 'question',
      id: 'q',
      seq: 9,
      threadId: 'a',
      text: '?',
      state: 'pending',
    };
    const tool: Item = {
      kind: 'tool',
      id: 't9',
      seq: 10,
      threadId: 'a',
      text: '',
      state: 'running',
    };
    const old: Item = {
      kind: 'system',
      id: 'o',
      seq: 0,
      threadId: 'a',
      text: '',
      state: 'complete',
    };
    const rows = fromTurns('a', [prompt, work, reply], [whole, asked, tool, old]);
    expect(rows.map((row) => row.id)).toEqual(['p', 'collapsed-t1', 'r', 'q']);
    expect(rows[2]).toBe(whole);
  });

  it('marks only the last span of a turn active when the rows are the transcript, as items do', () => {
    const running = { ...work, unfinished: 1 };
    const later = { ...work, id: 't2', seq: 5, through: 6, unfinished: 0 };
    const rows = fromTurns('a', [prompt, running, reply, later], [], true, true);
    expect(rows.filter((row) => row.kind === 'collapsed').map((row) => row.active)).toEqual([
      false,
      true,
    ]);
  });

  it('folds a shown entry whose held copy turned background into the work before it', () => {
    const background: Item = { ...reply, threadId: 'a', display: 'background' };
    const rows = fromTurns('a', [prompt, work, reply], [background], false, true);
    expect(rows.map((row) => row.id)).toEqual(['p', 'collapsed-t1']);
    expect(rows[1]).toMatchObject({ seqs: { seq: 2, through: reply.seq } });
  });

  it('folds held tool calls no row counts yet when the rows are the transcript', () => {
    const call = (id: string, seq: number): Item => ({
      kind: 'tool',
      id,
      seq,
      threadId: 'a',
      text: '',
      state: 'complete',
      tool: { name: 'bash', arguments: {} },
    });
    const rows = fromTurns(
      'a',
      [prompt, work, reply],
      [call('t9', 9), call('t10', 10)],
      false,
      true,
    );
    expect(rows.map((row) => row.id)).toEqual(['p', 'collapsed-t1', 'r', 'collapsed-t9']);
  });

  it('shows a prompt from a row as the daemon serializes it, without the copy in its message', () => {
    const row = JSON.parse(
      '{"entries":[{"kind":"user","id":"p","seq":1,"state":"complete","at":"2026-11-16T10:00:00Z","text":"Ask about turns","message":{"type":"text"}},' +
        '{"kind":"work","id":"t1","seq":2,"through":3,"events":2,"startAt":null,"endAt":null,"unfinished":1,"lastTool":"bash"},' +
        '{"kind":"assistant","id":"r","seq":4,"state":"complete","text":"A reply cut at a KiB","textBytes":4096}]}',
    ) as { entries: TurnEntry[] };
    const rows = fromTurns('a', row.entries, []);
    expect(userMessageText(rows[0] as Item)).toBe('Ask about turns');
    expect(rows[1]).toMatchObject({ kind: 'collapsed', active: true });
    expect(rows[2]).toMatchObject({ text: 'A reply cut at a KiB', textBytes: 4096 });
  });
});
