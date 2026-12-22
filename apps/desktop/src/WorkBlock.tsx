import { Fragment } from 'react';
import { EditGroup, groupTrace, Reasoning, ToolGroup, ToolLine, workCounts } from './Trace';
import { Timestamp } from './Timestamp';
import { CREATED_DOCUMENTS, isBlankReply } from './transcriptView';
import type { Item, ThreadActivity } from './types';

export interface WorkRun {
  kind: 'work';
  id: string;
  items: Item[];
  /** The thread's newest run while the thread runs: more work may join it. */
  continuing: boolean;
  compactionsBefore: number;
}

interface WorkEntryMeta {
  /** Exclusive index in the input `items` array right after this entry's last item. */
  endItem: number;
  /** Cumulative compaction count after this entry. */
  compactionsAfter: number;
}

/**
 * Incremental version of `groupWork` that reuses settled prefix entries by
 * reference identity when only the tail of `items` changes (e.g., streaming tokens).
 */
export function createWorkGrouper() {
  let prevItems: readonly Item[] = [];
  let prevContinuing = false;
  let prevEntries: (Item | WorkRun)[] = [];
  let prevMeta: WorkEntryMeta[] = [];

  return (items: Item[], continuing: boolean): (Item | WorkRun)[] => {
    let common = 0;
    const minLen = Math.min(prevItems.length, items.length);
    while (common < minLen && prevItems[common] === items[common]) common++;

    if (common === items.length && common === prevItems.length && continuing === prevContinuing) {
      return prevEntries;
    }

    // Keep the longest settled prefix ending at or before `common`, strictly
    // before the previous tail (so `continuing` is guaranteed false), and only
    // step back past a trailing `work` run when the first changed item could
    // merge into it (a work item, a blank assistant skipped before a work item,
    // or end-of-list where `continuing` might change).
    const split = (() => {
      let idx = 0;
      const limit = prevEntries.length - 1;
      while (idx < limit && prevMeta[idx].endItem <= common) idx++;
      const next = items[common];
      const couldMergeOrFlip =
        next === undefined ||
        isBlankReply(next) ||
        (next.kind === 'tool' &&
          !(CREATED_DOCUMENTS[next.tool?.name ?? ''] && !next.originThreadId)) ||
        next.kind === 'reasoning' ||
        next.kind === 'compaction';
      if (couldMergeOrFlip) {
        while (idx > 0 && prevEntries[idx - 1].kind === 'work') idx--;
      }
      return idx;
    })();

    const startItem = split > 0 ? prevMeta[split - 1].endItem : 0;
    let compactions = split > 0 ? prevMeta[split - 1].compactionsAfter : 0;
    const entries: (Item | WorkRun)[] = split > 0 ? prevEntries.slice(0, split) : [];
    const meta: WorkEntryMeta[] = split > 0 ? prevMeta.slice(0, split) : [];

    for (let i = startItem; i < items.length; i++) {
      const item = items[i];
      if (isBlankReply(item)) continue;
      if (
        item.kind === 'tool' &&
        CREATED_DOCUMENTS[item.tool?.name ?? ''] &&
        !item.originThreadId
      ) {
        entries.push(item);
        meta.push({ endItem: i + 1, compactionsAfter: compactions });
      } else if (item.kind === 'tool' || item.kind === 'reasoning' || item.kind === 'compaction') {
        const previous = entries.at(-1);
        if (previous?.kind === 'work') {
          previous.items.push(item);
          if (item.kind === 'compaction') compactions++;
          meta[meta.length - 1].endItem = i + 1;
          meta[meta.length - 1].compactionsAfter = compactions;
        } else {
          const compactionsBefore = compactions;
          if (item.kind === 'compaction') compactions++;
          entries.push({
            kind: 'work',
            id: item.id,
            items: [item],
            continuing: false,
            compactionsBefore,
          });
          meta.push({ endItem: i + 1, compactionsAfter: compactions });
        }
      } else {
        entries.push(item);
        meta.push({ endItem: i + 1, compactionsAfter: compactions });
      }
    }
    const last = entries.at(-1);
    if (continuing && last?.kind === 'work') last.continuing = true;

    prevItems = items;
    prevContinuing = continuing;
    prevEntries = entries;
    prevMeta = meta;
    return entries;
  };
}

/**
 * The transcript's entries: each run of work folded into one, and the rest as
 * they are. Viewed images stay folded with the work. Only videos show below it.
 */
export function groupWork(items: Item[], continuing: boolean): (Item | WorkRun)[] {
  const entries: (Item | WorkRun)[] = [];
  let compactions = 0;
  for (const item of items) {
    if (isBlankReply(item)) continue;
    // A created plan or brief is a result the user keeps seeing, so it stands
    // outside the work runs.
    if (item.kind === 'tool' && CREATED_DOCUMENTS[item.tool?.name ?? ''] && !item.originThreadId)
      entries.push(item);
    else if (item.kind === 'tool' || item.kind === 'reasoning' || item.kind === 'compaction') {
      const previous = entries.at(-1);
      if (previous?.kind === 'work') previous.items.push(item);
      else
        entries.push({
          kind: 'work',
          id: item.id,
          items: [item],
          continuing: false,
          compactionsBefore: compactions,
        });
      if (item.kind === 'compaction') compactions++;
    } else entries.push(item);
  }
  const last = entries.at(-1);
  if (continuing && last?.kind === 'work') last.continuing = true;
  return entries;
}

export function WorkContent({ run }: { run: WorkRun }) {
  const compactions = new Map(
    run.items
      .filter((item) => item.kind === 'compaction')
      .map((item, index) => [item.id, run.compactionsBefore + index + 1]),
  );
  return (
    <div className="work-content">
      {workTimeline(run.items).map(({ entry, at }, index, timeline) => (
        <Fragment key={'items' in entry ? entry.items[0].id : entry.id}>
          {at && (
            <div className="work-timestamp">
              <Timestamp at={at} format="time" />
            </div>
          )}
          <article className={`message ${entry.kind === 'thoughts' ? 'reasoning' : 'tool'}`}>
            {entry.kind === 'edits' ? (
              <EditGroup
                items={entry.items}
                continuing={run.continuing && index === timeline.length - 1}
              />
            ) : entry.kind === 'exploration' ? (
              <ToolGroup
                items={entry.items}
                continuing={run.continuing && index === timeline.length - 1}
              />
            ) : entry.kind === 'thoughts' ? (
              <Reasoning items={entry.items} />
            ) : entry.kind === 'compaction' ? (
              <div
                className="compaction-divider"
                role="separator"
                aria-label={`Context compacted ${compactions.get(entry.id)} times`}
                title={`Context compacted ${compactions.get(entry.id)} times`}
              >
                <span>{`Context compacted x${compactions.get(entry.id)}`}</span>
              </div>
            ) : (
              <ToolLine item={entry} />
            )}
          </article>
        </Fragment>
      ))}
    </div>
  );
}

export function workTimeline(items: Item[]) {
  let lastMinute = -Infinity;
  return groupTrace(items).map((entry) => {
    const members = 'items' in entry ? entry.items : [entry];
    const at = members.find((item) => Number.isFinite(Date.parse(item.at ?? '')))?.at;
    const minute = Math.floor(Date.parse(at ?? '') / 60_000);
    const show = minute > lastMinute;
    if (show) lastMinute = minute;
    return { entry, at: show ? at : undefined };
  });
}

const counted = (count: number, one: string, many: string) =>
  count ? `${count} ${count === 1 ? one : many}` : '';

/** What finished work did, as one line: the files it edited, the commands it ran and how many of those failed. */
export function workDone(items: Item[]): string {
  const { files, commands, failed } = workCounts(items);
  const edited = counted(files, 'file', 'files');
  const ran = counted(commands, 'command', 'commands');
  return [edited && `edited ${edited}`, ran && `ran ${ran}`, counted(failed, 'failed', 'failed')]
    .filter(Boolean)
    .join(' · ');
}

/** A thread's totals in one line, or nothing when it changed no file and ran no command. */
export function threadTotals(stats: Pick<ThreadActivity, 'files'> & { commands: number }): string {
  return [
    counted(stats.files.length, 'file changed', 'files changed'),
    counted(stats.commands, 'command', 'commands'),
  ]
    .filter(Boolean)
    .join(' · ');
}
