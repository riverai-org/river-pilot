import { Fragment } from 'react';
import { EditGroup, groupTrace, Reasoning, ToolGroup, ToolLine, workCounts } from './Trace';
import { Timestamp } from './Timestamp';
import { CREATED_DOCUMENTS } from './transcriptView';
import type { Item, ThreadActivity } from './types';

export interface WorkRun {
  kind: 'work';
  id: string;
  items: Item[];
  /** The thread's newest run while the thread runs: more work may join it. */
  continuing: boolean;
  compactionsBefore: number;
}

/**
 * The transcript's entries: each run of work folded into one, and the rest as
 * they are. A viewed image is the agent looking, so it folds with the rest of
 * the work; an image reaches the conversation only where the agent puts it.
 */
export function groupWork(items: Item[], continuing: boolean): (Item | WorkRun)[] {
  const visible = items.filter((item) => item.kind !== 'assistant' || item.text.trim());
  const entries: (Item | WorkRun)[] = [];
  let compactions = 0;
  for (const item of visible) {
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
