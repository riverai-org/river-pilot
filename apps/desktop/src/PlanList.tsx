import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { act as dispatch, workflow } from './api';
import { hostName, isLocal, useHosts } from './hosts';
import { ActionMenu, below, type MenuAction, type MenuPlace } from './ActionMenu';
import { FileList, type FileColumn } from './FileList';
import { warpAccent } from './warpStyle';
import type { PlanIndex } from './planStore';
import { Timestamp } from './Timestamp';
import type { Artifact, NeedsHuman, PlanSummary, Thread } from './types';
import { openPlanClicked, openPlanOwnerClicked, trashPlanClicked } from './planButtons';

export function planRows(index: PlanIndex, threadId?: string) {
  const owners = new Map(index.threads.map((t) => [t.id, t]));
  const warps = new Map(index.warps.map((w) => [w.id, w]));
  return index.plans.flatMap((plan) => {
    const thread = owners.get(plan.threadId);
    const delegated =
      !!threadId && threadId !== plan.threadId && !!plan.previousOwners?.includes(threadId);
    if (!thread || (threadId && threadId !== thread.id && !delegated)) return [];
    const creator = owners.get(plan.previousOwners?.[0] ?? plan.threadId);
    return [
      {
        plan,
        thread,
        delegated,
        warp: creator?.warp ? warps.get(creator.warp) : undefined,
        created: plan.createdAt ?? (plan.revision === 1 ? plan.at : undefined),
      },
    ];
  });
}

type PlanRow = ReturnType<typeof planRows>[number];

/** Completed and uncancelled tasks, from a summary's `tasks` or an older daemon's `todos`. */
export function taskCounts(plan: PlanSummary) {
  if (plan.tasks) return plan.tasks;
  const counted = plan.todos?.filter((task) => task.status !== 'cancelled') ?? [];
  return {
    done: counted.filter((task) => task.status === 'completed').length,
    total: counted.length,
  };
}

export type PlanStage = 'Planning' | 'Approved' | 'Building' | 'Done';

const WORKING = ['running', 'waiting', 'delegating'];

/**
 * Where a plan stands, read from what River Pilot records: Done once completed,
 * Building while its owner works on the request Build started, Approved
 * when Build started the current revision, and Planning otherwise.
 */
export function planStage(
  plan: Pick<Artifact, 'state' | 'builtRevision' | 'buildRequest' | 'revision'>,
  owner?: Partial<Pick<Thread, 'status' | 'requestId' | 'peerOnly'>>,
): PlanStage {
  if (plan.state === 'completed') return 'Done';
  if (plan.builtRevision === undefined) return 'Planning';
  if (
    owner?.status &&
    WORKING.includes(owner.status) &&
    !owner.peerOnly &&
    !!plan.buildRequest &&
    owner.requestId === plan.buildRequest
  )
    return 'Building';
  return plan.builtRevision === plan.revision ? 'Approved' : 'Planning';
}

/** The stage of a plan, or what kind of document a brief, benchmark or handoff is. */
export function planLabel(
  plan: Pick<Artifact, 'kind' | 'state' | 'builtRevision' | 'buildRequest' | 'revision'>,
  owner?: Partial<Pick<Thread, 'status' | 'requestId' | 'peerOnly'>>,
) {
  return plan.kind === 'plan'
    ? planStage(plan, owner)
    : { brief: 'Brief', benchmark: 'Benchmark', handoff: 'Handoff' }[plan.kind];
}

export function PlanList({
  index,
  error,
  retry,
  threadId,
  open,
  create,
  delegate = false,
  needs = [],
  selectThread,
}: {
  index?: PlanIndex;
  error: string;
  retry(): void;
  threadId: string;
  open(plan: PlanSummary): void;
  create(): void;
  /** The thread acts for the user: list every thread's plans with review controls. */
  delegate?: boolean;
  needs?: readonly NeedsHuman[];
  selectThread?(id: string): void;
}) {
  const hosts = useHosts();
  /** A plan's row in the list, clicked or opened from the keyboard. */
  const openPlan = (plan: PlanSummary) => openPlanClicked(() => open(plan));
  const [all, setAll] = useState(delegate);
  const [commenting, setCommenting] = useState('');
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const comment = drafts[commenting] ?? '';
  const setComment = (text: string) => setDrafts((all) => ({ ...all, [commenting]: text }));
  const [busy, setBusy] = useState('');
  const [actionError, setActionError] = useState('');
  const [menu, setMenu] = useState<{ id: string; at: MenuPlace }>();
  const commentArea = useRef<HTMLTextAreaElement>(null);
  useEffect(() => commentArea.current?.focus(), [commenting]);
  const rows = index ? planRows(index, all ? undefined : threadId) : [];
  async function act(plan: PlanSummary, operation: 'restore_plan' | 'trash_plan') {
    setBusy(plan.id);
    setActionError('');
    try {
      await workflow(plan.threadId, operation, {
        id: plan.id,
        revision: plan.revision,
      });
    } catch (error) {
      setActionError(String(error));
    } finally {
      setBusy('');
    }
  }
  async function sendComment(plan: PlanSummary) {
    const text = comment.trim();
    if (!text) return;
    setBusy(plan.id);
    setActionError('');
    try {
      await dispatch({
        action: 'send',
        id: plan.threadId,
        prompt: `Revise the plan "${plan.title}" (ID ${plan.id}, revision ${plan.revision}): ${text}`,
        skills: [],
        attachments: [],
        delivery: 'queue',
      });
      setCommenting('');
      setDrafts((all) => {
        const next = { ...all };
        delete next[plan.id];
        return next;
      });
    } catch (error) {
      setActionError(String(error));
    } finally {
      setBusy('');
    }
  }
  const questions = (owner: string) =>
    needs.filter(
      (need) =>
        need.threadId === owner &&
        !need.dismissed &&
        (need.kind === 'question' || need.kind === 'decision'),
    ).length;
  function rowActions({ plan, thread, delegated }: PlanRow): MenuAction[] {
    const unavailable =
      busy || WORKING.includes(thread.status) ? 'The owner is working' : undefined;
    const actions: MenuAction[] = [];
    if (selectThread)
      actions.push({
        label: `Open ${thread.title}`,
        run: () => openPlanOwnerClicked(() => selectThread(thread.id)),
      });
    if (delegated || plan.kind !== 'plan') return actions;
    if (delegate && !plan.trashed && plan.state !== 'completed' && thread.id !== threadId)
      actions.push({
        label: 'Comment…',
        unavailable: busy ? 'Sending' : undefined,
        run: () => {
          setCommenting(plan.id);
        },
      });
    actions.push({
      label: plan.trashed ? 'Restore plan' : 'Move to Trash',
      unavailable,
      run: plan.trashed
        ? () => {
            void act(plan, 'restore_plan');
          }
        : () => trashPlanClicked(() => void act(plan, 'trash_plan')),
    });
    return actions;
  }
  const columns: FileColumn<PlanRow>[] = [
    {
      id: 'title',
      label: 'Title',
      value: ({ plan }) => plan.title,
      cell: ({ plan, thread, delegated }) => {
        const tasks = taskCounts(plan);
        const info = [
          thread.title,
          `r${plan.revision}`,
          tasks.total && `${tasks.done}/${tasks.total} tasks`,
          !isLocal(thread, hosts) && `on ${hostName(thread, hosts)}`,
          plan.summary,
        ]
          .filter(Boolean)
          .join(' · ');
        const n = delegate && thread.id !== threadId ? questions(thread.id) : 0;
        return (
          <div className="plan-file-title" title={info}>
            <strong>{plan.title}</strong>
            {delegated && <span title={`Delegated to ${thread.title}`}>↗</span>}
            {!!n && (
              <span className="plan-questions">
                {n} open {n === 1 ? 'question' : 'questions'}
              </span>
            )}
            <span
              className={`plan-state ${plan.kind === 'plan' && plan.state !== 'completed' ? 'active' : ''}`}
            >
              {planLabel(plan, thread)}
            </span>
          </div>
        );
      },
    },
    {
      id: 'warp',
      label: 'Warp',
      width: '20%',
      value: ({ warp }) => warp?.name,
      cell: ({ warp }) =>
        warp ? (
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
        ),
    },
    ...(['Created', 'Edited'] as const).map((label): FileColumn<PlanRow> => {
      const at = (row: PlanRow) => (label === 'Created' ? row.created : row.plan.at);
      return {
        id: label.toLowerCase(),
        label,
        width: '66px',
        descending: true,
        value: (row) => {
          const date = at(row);
          return date ? Date.parse(date) : undefined;
        },
        cell: (row) =>
          at(row) ? (
            <Timestamp at={at(row)} format="date" />
          ) : (
            <span className="muted" title="Creation date unavailable">
              —
            </span>
          ),
      };
    }),
  ];
  const selected = rows.find(({ plan }) => plan.id === menu?.id);
  return (
    <section className="document-body plan-index" aria-label="Plans list">
      <header className="index-heading">
        <div>
          <h1>
            <svg className="plan-index-icon" viewBox="0 0 20 20" aria-hidden="true">
              <path d="M7 4h10M7 10h10M7 16h10M2 4l1 1 2-2M2 10l1 1 2-2M2 16l1 1 2-2" />
            </svg>
            Plans
          </h1>
        </div>
        <button
          type="button"
          className="new-plan-button"
          onClick={() => {
            create();
          }}
          aria-label="New plan"
        >
          <span aria-hidden="true">+</span> New plan
        </button>
      </header>
      {error && (
        <div className="plan-load-error" role="alert">
          <p>Couldn't load the plans list: {error}</p>
          <button type="button" onClick={retry}>
            Retry
          </button>
        </div>
      )}
      {actionError && <p role="alert">{actionError}</p>}
      {!!index?.unreachable?.length && (
        <p className="muted" role="status">
          {index.unreachable.map((host) => (
            <span key={host.name} title={host.error}>
              {host.name} unreachable; its plans are not listed.{' '}
            </span>
          ))}
          <button type="button" onClick={retry}>
            Retry
          </button>
        </p>
      )}
      {!index && !error && <p role="status">Loading plans…</p>}
      {index && (
        <FileList
          label="Plans"
          rows={rows}
          columns={columns}
          preferenceKey="river-pilot-plan-hidden-columns"
          defaultSort="edited"
          rowKey={({ plan }) => plan.id}
          rowLabel={({ plan }) => plan.title}
          open={({ plan }) => openPlan(plan)}
          searchText={({ plan, thread, warp }) =>
            [plan.title, plan.summary, thread.title, warp?.name].join(' ')
          }
          toolbar={
            <label className="checkbox">
              <input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} />
              All threads
            </label>
          }
          empty="No plans yet. Ask the agent for a plan or write one here."
          section={({ plan }) => (plan.trashed ? 'Trash' : undefined)}
          summary={(matches) => {
            const owned = matches.filter((r) => !r.delegated);
            const notes = owned.filter((r) => r.plan.kind !== 'plan').length;
            const done = owned.filter(
              (r) => r.plan.kind === 'plan' && r.plan.state === 'completed',
            ).length;
            return (
              <div className="index-counts">
                {owned.length - notes - done} active · {done} completed
                {notes > 0 && ` · ${notes} ${notes === 1 ? 'note' : 'notes'}`}
              </div>
            );
          }}
          actions={(row) =>
            rowActions(row).length > 0 && (
              <button
                type="button"
                aria-label={`Actions for ${row.plan.title}`}
                aria-haspopup="menu"
                aria-expanded={menu?.id === row.plan.id}
                onClick={(e) => {
                  setMenu({ id: row.plan.id, at: below(e.currentTarget) });
                }}
              >
                ⋯
              </button>
            )
          }
          detail={({ plan, thread }) =>
            commenting === plan.id && (
              <form
                className="plan-comment"
                onSubmit={(e) => {
                  e.preventDefault();
                  void sendComment(plan);
                }}
              >
                <textarea
                  ref={commentArea}
                  aria-label={`Revision request for ${plan.title}`}
                  value={comment}
                  onChange={(e) => setComment(e.target.value)}
                />
                <button
                  type="button"
                  onClick={() => {
                    setCommenting('');
                  }}
                >
                  Cancel
                </button>
                <button type="submit" disabled={!comment.trim() || !!busy}>
                  Send to {thread.title}
                </button>
              </form>
            )
          }
        />
      )}
      {menu && selected && (
        <ActionMenu
          at={menu.at}
          label={`Actions for ${selected.plan.title}`}
          actions={rowActions(selected)}
          close={() => setMenu(undefined)}
        />
      )}
    </section>
  );
}
