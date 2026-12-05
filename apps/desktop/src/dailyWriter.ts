import type { DailyOp } from './types';

/** Window event asking the workspace pane to open Daily at a day, block, or subpage. */
export const OPEN_DAILY = 'river-pilot-open-daily';

export interface OpenDaily {
  date: string;
  block?: string;
  page?: string;
}

export function openDaily(request: OpenDaily) {
  window.dispatchEvent(new CustomEvent<OpenDaily>(OPEN_DAILY, { detail: request }));
}

/** `retried` marks an edit already sent again once after a rejection. */
const UNSAVED_KEY = 'river-pilot-daily-unsaved';
let unsavedTexts: string[] = (() => {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(UNSAVED_KEY) ?? '[]');
    return Array.isArray(saved) ? saved.filter((text) => typeof text === 'string') : [];
  } catch {
    return [];
  }
})();
const unsavedListeners = new Set<() => void>();

/**
 * Text the user typed on Daily that could not be saved anywhere. It outlives
 * the view and the app session, until the user retries or discards it.
 */
export const unsavedDaily = {
  get: (): readonly string[] => unsavedTexts,
  subscribe(listener: () => void) {
    unsavedListeners.add(listener);
    return () => void unsavedListeners.delete(listener);
  },
  set(texts: string[]) {
    unsavedTexts = texts;
    localStorage.setItem(UNSAVED_KEY, JSON.stringify(texts));
    for (const listener of unsavedListeners) listener();
  },
  add: (text: string) => unsavedDaily.set([...unsavedTexts, text]),
  remove: (index: number) =>
    unsavedDaily.set([...unsavedTexts.slice(0, index), ...unsavedTexts.slice(index + 1)]),
};

type Job = { edit: { block: string; text: string; retried?: boolean } } | { op: DailyOp };

/** The block a job writes to. */
function target(job: Job): string | undefined {
  if ('edit' in job) return job.edit.block;
  return 'id' in job.op ? job.op.id : 'block' in job.op ? job.op.block : undefined;
}

/**
 * Sends the Daily view's changes one at a time, in order, so a block's
 * insert lands before its edits and each edit names the revision the last
 * one produced. Text edits to the same block coalesce while they wait, so
 * typing sends one write per round trip, not one per keystroke.
 *
 * A rejected text edit is sent once more after the view rereads the day
 * (`resume`), which settles a race with an agent's change. When a block's
 * text still cannot be saved (the edit fails again, or the block's insert
 * fails because its place is gone), the writer drops that block's writes and
 * hands its latest text to `rescue`, so the view can keep it as a new item;
 * later writes go on. Text whose new item fails too goes to `unsaved`, for
 * the user to retry (`keep`) or discard. Other rejected changes are dropped.
 */
export class DailyWriter {
  private readonly revisions = new Map<string, number>();
  private queue: Job[] = [];
  private running = false;
  private halted = false;

  constructor(
    private readonly send: (op: DailyOp) => Promise<unknown>,
    /** A write failed and the queue stalled; the view should reload and `resume`. */
    private readonly failed: (error: unknown) => void,
    /** Every queued write finished. */
    private readonly idle: () => void,
    /** The insert that keeps text which could not be saved where it was. */
    private readonly rescue: (text: string) => Extract<DailyOp, { op: 'insert' }>,
    /** Text that could not be saved even as a new item. */
    private readonly unsaved: (text: string) => void,
  ) {}

  /** Inserts made by `keep`; one that fails goes to `unsaved` instead. */
  private readonly rescued = new Set<string>();

  /** Whether a rejected write stopped the queue until `resume`. */
  get stalled(): boolean {
    return this.halted;
  }

  /** Saves text as a new item: rescued text, or text the user retries. */
  keep(text: string) {
    const insert = this.rescue(text);
    this.rescued.add(insert.id);
    this.op(insert);
  }

  /** Whether writes are queued or in flight, so server state may be behind. */
  get busy(): boolean {
    return this.running || this.halted || this.queue.length > 0;
  }

  /** The text each block will have once its queued edits land. */
  get drafts(): Map<string, string> {
    const drafts = new Map<string, string>();
    for (const job of this.queue) if ('edit' in job) drafts.set(job.edit.block, job.edit.text);
    return drafts;
  }

  /** Blocks the user added that the queue has not saved yet. */
  get inserts(): Set<string> {
    return new Set(
      this.queue.flatMap((job) => ('op' in job && job.op.op === 'insert' ? [job.op.id] : [])),
    );
  }

  /** Restarts a stalled queue at the revisions of a fresh read. */
  resume(blocks: readonly { id: string; revision: number }[]) {
    for (const block of blocks) this.revisions.set(block.id, block.revision);
    this.halted = false;
    void this.pump();
  }

  /** Revisions from a fresh read. Only taken while idle, when they are current. */
  known(blocks: readonly { id: string; revision: number }[]) {
    if (this.busy) return;
    for (const block of blocks) this.revisions.set(block.id, block.revision);
  }

  edit(block: string, text: string) {
    const last = this.queue.at(-1);
    if (last && 'edit' in last && last.edit.block === block) {
      last.edit = { ...last.edit, text };
    } else {
      this.queue.push({ edit: { block, text } });
    }
    void this.pump();
  }

  op(op: DailyOp) {
    if (op.op === 'insert') this.revisions.set(op.id, 1);
    this.queue.push({ op });
    void this.pump();
  }

  private async pump() {
    if (this.running || this.halted) return;
    this.running = true;
    let job: Job | undefined;
    try {
      for (job = this.queue.shift(); job; job = this.queue.shift()) {
        const op: DailyOp =
          'op' in job
            ? job.op
            : {
                op: 'edit',
                block: job.edit.block,
                revision: this.revisions.get(job.edit.block) ?? 1,
                text: job.edit.text,
              };
        const result = (await this.send(op)) as { id?: unknown; revision?: unknown } | null;
        if (typeof result?.id === 'string' && typeof result.revision === 'number')
          this.revisions.set(result.id, result.revision);
      }
    } catch (error) {
      const edit = job && 'edit' in job ? job.edit : undefined;
      if (edit && !edit.retried) {
        // Send it once more after the view rereads the day, unless a newer
        // edit to the block is already waiting.
        if (!this.queue.some((next) => 'edit' in next && next.edit.block === edit.block))
          this.queue.unshift({ edit: { ...edit, retried: true } });
        this.halted = true;
      } else if (job && ('edit' in job || job.op.op === 'insert')) {
        this.abandon(job);
      }
      this.failed(error);
    } finally {
      this.running = false;
    }
    if (!this.busy) this.idle();
    else void this.pump();
  }

  /** Drops every write to the rejected job's block and rescues its latest text. */
  private abandon(job: Job) {
    const block = target(job);
    let text = 'edit' in job ? job.edit.text : job.op.op === 'insert' ? job.op.text : '';
    this.queue = this.queue.filter((next) => {
      if (target(next) !== block) return true;
      if ('edit' in next) text = next.edit.text;
      return false;
    });
    if (!text.trim()) return;
    if (block && this.rescued.delete(block)) this.unsaved(text);
    else this.keep(text);
  }
}
