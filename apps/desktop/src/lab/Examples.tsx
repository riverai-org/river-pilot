import { useRef, useState, type ComponentType } from 'react';
import { ActionLine } from '../ActionLine';
import { ApprovalPanel } from '../Approval';
import { ChoiceTiles, ThreadListSwatch } from '../ChoiceTiles';
import { Markdown } from '../Markdown';
import { DeliveryMark } from '../DeliveryMark';
import { EffortSlider } from '../EffortSlider';
import { InlineDiff } from '../InlineDiff';
import { PlanTasks } from '../PlanTasks';
import { PrMergeState } from '../PrMergeState';
import { RetryStatus } from '../RetryStatus';
import { ThreadIndicator } from '../ThreadIndicator';
import { waitingForLabel } from '../ThreadWaits';
import { useThreadTooltips } from '../ThreadTooltip';
import { report } from '../report';
import type { PlanTask, Snapshot } from '../types';
import { overviewPrs } from './fixtures/overview';
import { scenes, type SceneName } from './scenes';

function Indicators() {
  const { threads, alerts } = scenes.states.commands.snapshot as Snapshot;
  return (
    <div className="lab-states">
      {threads.map((thread) => (
        <div key={thread.id}>
          <ThreadIndicator
            status={thread.status}
            unread={thread.unread}
            alerts={alerts[thread.id]}
            parent={thread.parent ?? undefined}
            delegation={thread.delegation}
            sleep={thread.sleep}
            persistent={thread.persistent}
            queuePaused={thread.queuePaused}
            nudge={thread.nudge}
            waitingOn={waitingForLabel(thread, {})}
            draft={thread.draft}
          />
          {thread.title}
        </div>
      ))}
    </div>
  );
}

function Delivery() {
  return (
    <div className="lab-states">
      {(['sending', 'received', 'read'] as const).map((receipt) => (
        <div key={receipt}>
          <DeliveryMark receipt={receipt} sentAt="2026-01-01T12:00:00Z" />
          {receipt}
        </div>
      ))}
    </div>
  );
}

function Retry() {
  const [now] = useState(() => Date.now());
  const retry = {
    attempt: 2,
    maxAttempts: 5,
    retryAt: new Date(now + 30000).toISOString(),
    reason: 'Sample retry',
  };
  const since = new Date(now - 60000).toISOString();
  return (
    <>
      <RetryStatus retry={retry} />
      <RetryStatus retry={{ ...retry, unreachableSince: since }} />
      <RetryStatus
        retry={{ ...retry, provider: 'Example', rateLimitedSince: since, busyScope: 'account' }}
      />
    </>
  );
}

function Tasks() {
  const [tasks, setTasks] = useState<PlanTask[]>([
    { id: 'a', content: 'Read the station data', status: 'completed' },
    {
      id: 'b',
      content: 'Check the tidal range against the reference table',
      status: 'in_progress',
    },
    { id: 'c', content: 'Publish the chart', status: 'pending' },
    { id: 'd', content: 'Export a second copy', status: 'cancelled' },
  ]);
  return (
    <PlanTasks
      tasks={tasks}
      onToggle={(task) =>
        setTasks(
          tasks.map((t) =>
            t.id === task.id
              ? { ...t, status: t.status === 'completed' ? 'pending' : 'completed' }
              : t,
          ),
        )
      }
    />
  );
}

function Checks() {
  const ref = useRef<HTMLDivElement>(null);
  useThreadTooltips(ref);
  const { threads } = scenes.threads.commands.snapshot as Snapshot;
  const { prs } = overviewPrs(threads);
  return (
    <div ref={ref}>
      {prs
        .filter((pr) => pr.state === 'OPEN')
        .map((pr) => (
          <div key={pr.id}>
            <strong>
              #{pr.number} · {pr.title}
            </strong>
            <PrMergeState pr={pr} fail={report} />
          </div>
        ))}
    </div>
  );
}

function Effort() {
  const [value, setValue] = useState('medium');
  const [disabled, setDisabled] = useState(false);
  return (
    <>
      <EffortSlider
        levels={['low', 'medium', 'high', 'max']}
        value={value}
        choose={setValue}
        disabled={disabled}
      />
      <p>Selected: {value}</p>
      <label>
        <input type="checkbox" checked={disabled} onChange={(e) => setDisabled(e.target.checked)} />{' '}
        Disabled
      </label>
    </>
  );
}

function Layout() {
  const [right, choose] = useState(false);
  return (
    <ChoiceTiles
      label="Thread list"
      search=""
      value={right}
      choose={choose}
      options={[false, true].map((mirrored) => ({
        value: mirrored,
        name: mirrored ? 'Right' : 'Left',
        about: `Thread list on the ${mirrored ? 'right' : 'left'}`,
        swatch: <ThreadListSwatch mirrored={mirrored} />,
      }))}
    />
  );
}

function Diff() {
  return (
    <InlineDiff
      label="stations.ts"
      before={'const stations = [\n  "Marina",\n  "Pier",\n];'}
      after={'const stations = [\n  "Marina",\n  "Point",\n  "Bay",\n];'}
      limit={3}
    />
  );
}

function Colors() {
  return (
    <div className="lab-states">
      {[
        'canvas',
        'panel',
        'surface',
        'sidebar',
        'text',
        'muted',
        'border',
        'accent',
        'selected',
        'unread',
        'success',
        'warning',
        'error',
        'brief',
      ].map((role) => (
        <div key={role}>
          <i style={{ background: `var(--${role})` }} />
          <code>--{role}</code>
        </div>
      ))}
    </div>
  );
}

function Approvals() {
  const id = scenes.approval.selected!;
  const items = scenes.approval.transcripts[id].items.filter(
    (item) => item.kind === 'approval' && item.state === 'pending',
  );
  return <ApprovalPanel threadId={id} items={items} fail={report} takeFocus={false} />;
}

function Activity() {
  const steps = ['Reading station data', 'Comparing tide tables', 'Checking the forecast'];
  const [step, setStep] = useState(0);
  return (
    <>
      <div className="trace activity-line">
        <ActionLine id={String(step)} parts={[{ text: steps[step] }]} />
      </div>
      <button onClick={() => setStep((step + 1) % steps.length)}>Next activity</button>
    </>
  );
}

function Formatting() {
  return (
    <Markdown
      text={
        '### Tidal range\n\nUse `range = high - low` to compare the **three stations**.\n\n| Station | Range |\n|---|---:|\n| Marina | 1.7 m |\n| Point | 2.2 m |\n| Bay | 3.1 m |\n\n> All measurements are in meters.'
      }
    />
  );
}

export const examples = [
  {
    name: 'Thread indicators',
    about: 'Compare active, unread, waiting, delegated, paused, failed and offline states.',
    Preview: Indicators,
    scene: 'states',
  },
  {
    name: 'Plan tasks',
    about: 'Toggle tasks to check progress, long labels and cancelled rows.',
    Preview: Tasks,
    scene: 'plan',
  },
  {
    name: 'Approval queue',
    about: 'Allow or decline a sample command, edit and tool request. Nothing runs.',
    Preview: Approvals,
    scene: 'approval',
  },
  {
    name: 'Markdown',
    about: 'Check headings, inline code, tables and quotations at narrow widths.',
    Preview: Formatting,
    scene: 'brief',
  },
  {
    name: 'Activity transitions',
    about: 'Step through tool activity and compare with reduced motion enabled.',
    Preview: Activity,
    scene: 'live-run',
  },
  {
    name: 'Message delivery',
    about: 'Compare a slow send, receipt by the host and a read message.',
    Preview: Delivery,
    scene: 'turn',
  },
  {
    name: 'Retry countdowns',
    about: 'Compare retries, an unreachable gateway and a busy account.',
    Preview: Retry,
    scene: 'live-run',
  },
  {
    name: 'Reasoning effort',
    about: 'Drag the slider, use the arrow keys or disable the control.',
    Preview: Effort,
    scene: 'model-menu',
  },
  {
    name: 'Layout choices',
    about: 'Switch the thread list between the left and right sides.',
    Preview: Layout,
    scene: 'mirrored',
  },
  {
    name: 'Pull request checks',
    about: 'Review failing checks, merge queue, draft and approval states.',
    Preview: Checks,
    scene: 'pull-requests',
  },
  {
    name: 'Inline diff',
    about: 'Expand a folded edit with added and removed lines.',
    Preview: Diff,
    scene: 'changes',
  },
  {
    name: 'Theme colors',
    about: 'Compare surface, text, selection and status tokens across palettes.',
    Preview: Colors,
    scene: 'themes',
  },
] satisfies { name: string; about: string; Preview: ComponentType; scene: SceneName }[];
