import { memo } from 'react';
import { activePlan, planProgress } from './composerAssist';
import { usePlans } from './planStore';
import type { Artifact, PlanTask } from './types';
import { openPlanClicked } from './planButtons';

/**
 * The plan a thread is working through, above the composer: each task with
 * its state, so what is done, under way and still to come reads at a glance.
 * The heading opens the plan.
 */
export const PlanStrip = memo(function PlanStrip({
  artifacts,
  open,
}: {
  /** The thread's plans and notes, from its details. */
  artifacts: readonly Artifact[] | undefined;
  open(document: string): void;
}) {
  const listed = activePlan(artifacts);
  // The store follows the plan's own changes; the details show it until the store has it.
  const stored = usePlans(listed ? [listed.id] : []);
  const plan = (listed && stored.plan(listed.id).plan) ?? listed;
  const tasks = (plan?.todos ?? []).filter((task) => task.status !== 'cancelled');
  const progress = plan && planProgress(tasks);
  if (!plan || !progress) return null;
  const done = tasks.filter((task) => task.status === 'completed').length;
  return (
    <section className="plan-strip" aria-label="Plan">
      <button
        type="button"
        className="plan-strip-heading"
        title="Open the plan"
        onClick={() => openPlanClicked(() => open(`artifact:${plan.id}`))}
      >
        <strong>Plan</strong>
        <span className="plan-strip-count">
          {done} of {tasks.length} done
        </span>
        <Chevron />
      </button>
      <ol className="plan-strip-tasks">
        {tasks.map((task) => (
          <li key={task.id} data-state={task.status}>
            <TaskMark status={task.status} />
            <span>{task.content}</span>
          </li>
        ))}
      </ol>
    </section>
  );
});

const marks: Record<PlanTask['status'], string> = {
  completed: 'Done',
  in_progress: 'In progress',
  pending: 'To do',
  cancelled: 'Cancelled',
};

/** A task's state as a small mark: a check, a spinner, or an empty circle still to fill. */
function TaskMark({ status }: { status: PlanTask['status'] }) {
  return (
    <span className="plan-task-mark" role="img" aria-label={marks[status]}>
      {status === 'completed' && (
        <svg viewBox="0 0 12 12" width="10" height="10" aria-hidden="true">
          <path
            d="M2.5 6.2 5 8.5 9.5 3.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )}
    </span>
  );
}

function Chevron() {
  return (
    <svg viewBox="0 0 10 10" width="9" height="9" aria-hidden="true">
      <path d="M3.5 2 6.5 5 3.5 8" fill="none" stroke="currentColor" strokeWidth="1.4" />
    </svg>
  );
}
