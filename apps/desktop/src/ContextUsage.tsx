import { useId, useState } from 'react';
import type { Config, RuntimeEvent, ThreadStats } from './types';

/**
 * The thread's stats as its owner last reported them. While the owner is
 * offline the hub answers from its replica, whose stats are empty, so those
 * never replace the owner's.
 */
export function useOwnerStats(
  threadId: string,
  stats: ThreadStats | undefined,
  ownerOffline: boolean,
): ThreadStats | undefined {
  const [kept, setKept] = useState({ threadId, stats });
  const same = kept.threadId === threadId;
  if (same && (ownerOffline || kept.stats === stats)) return kept.stats;
  const next = { threadId, stats: same && ownerOffline ? kept.stats : stats };
  setKept(next);
  return next.stats;
}

export function applyContextEvent(stats: ThreadStats, event: RuntimeEvent): ThreadStats {
  if (event.kind === 'compaction')
    return {
      ...stats,
      usage: null,
      context: null,
      compactions: event.compactions ?? stats.compactions,
    };
  if (event.kind === 'context' && event.breakdown) return { ...stats, context: event.breakdown };
  if (event.kind !== 'usage' || event.used === undefined || event.window === undefined)
    return stats;
  const measured = event.estimated && !stats.usage?.estimated ? stats.usage : null;
  return {
    ...stats,
    usage: {
      used: measured ? measured.used : event.used,
      window: event.window,
      trigger: event.trigger,
      estimated: measured ? false : (event.estimated ?? false),
    },
  };
}

const PARTS: { key: keyof NonNullable<ThreadStats['context']>; label: string }[] = [
  { key: 'system', label: 'System prompt' },
  { key: 'tools', label: 'Tool definitions' },
  { key: 'projectDocs', label: 'Instruction files' },
  { key: 'skills', label: 'Skills list' },
  { key: 'summary', label: 'Compacted history' },
  { key: 'conversation', label: 'Conversation' },
];

const compact = (tokens: number) =>
  tokens >= 1_000_000
    ? `${(tokens / 1_000_000).toFixed(1)}M`
    : tokens >= 1000
      ? `${(tokens / 1000).toFixed(tokens >= 100_000 ? 0 : 1)}K`
      : String(tokens);

export function triggerFor(config: Config, usage: { window: number; trigger?: number | null }) {
  if (usage.trigger) return usage.trigger;
  return Math.max(
    0,
    Math.round(usage.window * config.harness.compactionThreshold) -
      config.harness.reservedOutputTokens,
  );
}

/**
 * The context button at the top right of the composer: a ring filled to the
 * share of the context window the last provider response used. Before the
 * first measured response, and after a compaction, the ring is empty and
 * shows no share: an estimate is never drawn as a reading. Either way it opens
 * the context popover, which also leads to the skills list.
 */
export function ContextRing({
  stats,
  config,
  open,
  toggle,
  stale = false,
}: {
  /** The owner's last stats; none while it is offline and none were kept. */
  stats: ThreadStats | undefined;
  config: Config;
  open: boolean;
  toggle(): void;
  stale?: boolean;
}) {
  const usage = measured(stats);
  const fraction = usage ? Math.min(1, usage.used / usage.window) : 0;
  const hot = !!usage && usage.used >= triggerFor(config, usage);
  const radius = 5.5;
  const circumference = 2 * Math.PI * radius;
  return (
    <button
      className={`context-ring ${hot ? 'hot' : ''}${stale ? ' stale' : ''}`}
      aria-label={
        !usage
          ? 'Context'
          : stale
            ? 'Context used, last reading while the owner is offline'
            : 'Context used'
      }
      aria-haspopup="dialog"
      aria-expanded={open}
      title={
        usage
          ? `${Math.round(fraction * 100)}% of ${compact(usage.window)} tokens · ${stale ? 'last reading; the owner is offline' : 'last provider response'} · click for the breakdown and the skills list`
          : 'Context · click for the skills list'
      }
      onClick={() => {
        toggle();
      }}
    >
      <svg viewBox="0 0 14 14" width="14" height="14" aria-hidden="true">
        <circle
          cx="7"
          cy="7"
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeOpacity="0.25"
          strokeWidth="1.6"
        />
        {usage && (
          <circle
            cx="7"
            cy="7"
            r={radius}
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            strokeDasharray={`${fraction * circumference} ${circumference}`}
            transform="rotate(-90 7 7)"
          />
        )}
      </svg>
      {usage && <span>{Math.round(fraction * 100)}%</span>}
    </button>
  );
}

/** The provider's own count of the context, or nothing while there is only an estimate. */
function measured(stats: ThreadStats | undefined) {
  const usage = stats?.usage;
  return usage && !usage.estimated && usage.window > 0 ? usage : null;
}

export function ContextUsage({
  stats,
  config,
  skills,
  close,
}: {
  stats: ThreadStats | undefined;
  config: Config;
  /** The link to the skills list, with the thread's context in one line. */
  skills: { summary: string; open(): void };
  close(): void;
}) {
  const usage = measured(stats);
  const summary = useId();
  return (
    <div className="context-usage" role="dialog" aria-label="Context usage">
      <div className="row">
        <strong>Context usage</strong>
        <button aria-label="Close context usage" onClick={close}>
          ×
        </button>
      </div>
      {stats && usage ? (
        <UsageBreakdown usage={usage} stats={stats} config={config} />
      ) : (
        <p className="muted">Usage shows after the agent's first response.</p>
      )}
      <div className="row context-skills-row">
        <button
          type="button"
          className="context-skills"
          aria-haspopup="dialog"
          aria-describedby={skills.summary ? summary : undefined}
          onClick={() => {
            skills.open();
          }}
        >
          Skills list
        </button>
        {skills.summary && (
          <span id={summary} className="summary">
            {skills.summary}
          </span>
        )}
      </div>
    </div>
  );
}

function UsageBreakdown({
  usage,
  stats,
  config,
}: {
  usage: NonNullable<ThreadStats['usage']>;
  stats: ThreadStats;
  config: Config;
}) {
  const breakdown = stats.context;
  const trigger = triggerFor(config, usage);
  const percent = Math.min(100, (usage.used / usage.window) * 100);
  const estimated = breakdown ? PARTS.reduce((sum, p) => sum + breakdown[p.key], 0) : 0;
  const scale = estimated > 0 ? usage.used / estimated : 0;
  const triggerPercent = Math.min(100, (trigger / usage.window) * 100);
  return (
    <>
      <div className="row muted">
        <span>{Math.round(percent)}% full</span>
        <span>
          {compact(usage.used)} / {compact(usage.window)} tokens
        </span>
      </div>
      <div className="context-bar" title={`Compacts at ${compact(trigger)} tokens`}>
        {breakdown &&
          PARTS.map((part) => (
            <span
              key={part.key}
              className={`part part-${part.key}`}
              style={{ width: `${((breakdown[part.key] * scale) / usage.window) * 100}%` }}
            />
          ))}
        {!breakdown && <span className="part part-conversation" style={{ width: `${percent}%` }} />}
        <span className="trigger" style={{ left: `${triggerPercent}%` }} />
      </div>
      <ul>
        {breakdown &&
          PARTS.map((part) => (
            <li key={part.key}>
              <span className={`swatch part-${part.key}`} />
              {part.label}
              <span className="tokens">{compact(Math.round(breakdown[part.key] * scale))}</span>
            </li>
          ))}
        <li>
          Compactions:
          <span className="tokens">{stats.compactions ?? 0}</span>
        </li>
        <li className="muted">
          Compaction runs at {compact(trigger)} tokens ({Math.round(triggerPercent)}%).
          {breakdown && ' Sizes are estimates scaled to the provider count.'}
        </li>
      </ul>
    </>
  );
}
