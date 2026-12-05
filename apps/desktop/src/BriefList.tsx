import { useState, type CSSProperties } from 'react';
import { FileList, type FileColumn } from './FileList';
import type { PlanIndex } from './planStore';
import { Timestamp } from './Timestamp';
import type { PlanSummary } from './types';
import { warpAccent } from './warpStyle';

/** Every brief in `index`, as a table: this thread's, or with All threads every thread's. */
export function BriefList({
  index,
  error,
  retry,
  threadId,
  open,
}: {
  index?: PlanIndex;
  error: string;
  retry(): void;
  threadId: string;
  open(brief: PlanSummary): void;
}) {
  const [all, setAll] = useState(true);
  const threads = new Map(index?.threads.map((thread) => [thread.id, thread]));
  const warps = new Map(index?.warps.map((warp) => [warp.id, warp]));
  const warpOf = (brief: PlanSummary) => warps.get(threads.get(brief.threadId)?.warp ?? '');
  const owner = (brief: PlanSummary) => threads.get(brief.threadId)?.title ?? '';
  const created = (brief: PlanSummary) =>
    brief.createdAt ?? (brief.revision === 1 ? brief.at : undefined);
  const columns: FileColumn<PlanSummary>[] = [
    {
      id: 'warp',
      label: 'Warp',
      width: '76px',
      value: (brief) => warpOf(brief)?.name,
      cell: (brief) => {
        const warp = warpOf(brief);
        return warp ? (
          <span
            className="warp-tag"
            title={warp.name}
            style={{ '--warp': warpAccent(warp) } as CSSProperties}
          >
            {warp.name}
          </span>
        ) : (
          <span className="muted" title="No warp">
            —
          </span>
        );
      },
    },
    {
      id: 'title',
      label: 'Title',
      value: (brief) => brief.title,
      cell: (brief) => (
        <span className="brief-title" title={`${brief.summary}\n${owner(brief)}`}>
          {brief.title}
        </span>
      ),
    },
    {
      id: 'created',
      label: 'Created',
      width: '84px',
      descending: true,
      value: created,
      cell: (brief) => <Timestamp at={created(brief)} format="date" />,
    },
    {
      id: 'edited',
      label: 'Edited',
      width: '84px',
      descending: true,
      value: (brief) => brief.at,
      cell: (brief) => <Timestamp at={brief.at} format="date" />,
    },
  ];
  const rows =
    index?.plans.filter((plan) => plan.kind === 'brief' && (all || plan.threadId === threadId)) ??
    [];
  return (
    <div className="document-body brief-list">
      {error && (
        <div className="plan-load-error" role="alert">
          <p>Couldn't load the briefs list: {error}</p>
          <button onClick={retry}>Retry</button>
        </div>
      )}
      {!!index?.unreachable?.length && (
        <p className="muted" role="status">
          {index.unreachable.map((host) => (
            <span key={host.name} title={host.error}>
              {host.name} unreachable; its briefs are not listed.{' '}
            </span>
          ))}
          <button onClick={retry}>Retry</button>
        </p>
      )}
      {!index && !error && <p role="status">Loading briefs…</p>}
      {index && (
        <FileList
          label="Briefs"
          rows={rows}
          columns={columns}
          preferenceKey="river-pilot-brief-hidden-columns"
          defaultSort="edited"
          rowKey={(brief) => brief.id}
          rowLabel={(brief) => brief.title}
          searchText={(brief) =>
            [brief.title, brief.summary, owner(brief), warpOf(brief)?.name].join(' ')
          }
          open={open}
          toolbar={
            <label className="checkbox">
              <input type="checkbox" checked={all} onChange={() => setAll(!all)} />
              All threads
            </label>
          }
          empty={all ? 'No briefs yet.' : 'This thread has no briefs.'}
        />
      )}
    </div>
  );
}
