import { useContext } from 'react';
import { ChatTextDirection, chatDir } from './chatTypography';
import type { PlanTask } from './types';

/**
 * A plan's task checklist with completed count, checkboxes, and status labels.
 * Interactive when `onToggle` is supplied (`PlanPane`); read-only when omitted
 * (Build-plan snapshots rendered in chat).
 */
export function PlanTasks({
  tasks,
  disabled = false,
  onToggle,
}: {
  tasks: readonly PlanTask[];
  disabled?: boolean;
  onToggle?(task: PlanTask): void;
}) {
  const dir = chatDir(useContext(ChatTextDirection));
  if (tasks.length === 0) return null;
  const completedCount = tasks.filter((task) => task.status === 'completed').length;
  const readOnly = !onToggle;
  return (
    <div className={readOnly ? 'plan-tasks readonly' : 'plan-tasks'} dir={dir ? 'ltr' : undefined}>
      <div className="plan-task-heading">
        <span>Tasks</span>
        <span>
          {completedCount} / {tasks.length}
        </span>
      </div>
      {tasks.map((task) => (
        <div className={`plan-task ${task.status}`} key={task.id}>
          <input
            type="checkbox"
            aria-label={onToggle ? `Complete ${task.content}` : task.content}
            checked={task.status === 'completed'}
            readOnly={readOnly}
            tabIndex={readOnly ? -1 : undefined}
            aria-disabled={readOnly ? true : undefined}
            disabled={
              readOnly ? task.status === 'cancelled' : disabled || task.status === 'cancelled'
            }
            onChange={onToggle ? () => onToggle(task) : undefined}
          />
          <span dir={dir}>{task.content}</span>
          {task.status === 'in_progress' && <small>In progress</small>}
        </div>
      ))}
    </div>
  );
}
