import { memo, useEffect, useState } from 'react';
import { type AttachState, chipView, formatGap, linkState, safeElapsedMs } from './HostChip';
import { SectionHeading } from './SectionHeading';
import { useHosts } from './hosts';
import { isIdle, isRunning } from './threadStatus';
import type { Thread } from './types';

/**
 * The status board's hosts: one row per machine, collapsible like Needs you.
 * A host that owns live threads here but is not configured or linked gets
 * an unreachable row from those threads, so rows never wait on a status
 * page. One whose threads here are all retired or deleted gets none.
 */
export const HostsBlock = memo(function HostsBlock({
  threads,
  unreachable = [],
  heading = true,
  hub,
}: {
  threads: Thread[];
  /** Hosts the last status page could not read, as `status_activity` names them. */
  unreachable?: { name: string; host?: string; error: string }[];
  /** Whether the collapsible "Hosts" heading shows; without it the table always does. */
  heading?: boolean;
  /** This window's link to its daemon while it is not live; the daemon's own row then shows it. */
  hub?: AttachState;
}) {
  const hosts = useHosts();
  const [expanded, setExpanded] = useState(true);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const counts = (hostId: string) => {
    const mine = threads.filter(
      (thread) => (thread.host ?? hosts.self.id) === hostId && thread.placement !== 'retired',
    );
    return {
      running: mine.filter((thread) => isRunning(thread.status)).length,
      idle: mine.filter((thread) => isIdle(thread.status)).length,
      waiting: mine.filter((thread) => thread.status === 'waiting').length,
      total: mine.length,
    };
  };
  const configured = new Set(
    hosts.config.hosts.flatMap(
      (entry) => hosts.hosts.find((link) => link.name === entry.name)?.id ?? [],
    ),
  );
  const unlinked = [
    ...new Set(
      threads.flatMap((thread) =>
        thread.host &&
        thread.host !== hosts.self.id &&
        thread.placement !== 'retired' &&
        !thread.deleted &&
        !configured.has(thread.host) &&
        !hosts.hosts.some((link) => link.id === thread.host && link.state === 'connected')
          ? [thread.host]
          : [],
      ),
    ),
  ].sort();
  const describe = (state: AttachState | null, name: string, pending?: { error: string }) => {
    const view = state
      ? chipView({ attach: state, now, synced: null, slow: false })
      : { kind: 'connecting' as const, host: name };
    if (view.kind === 'migrating') {
      const m = view.migration;
      const pct = m.percent !== undefined ? ` ${Math.min(100, Math.max(0, m.percent))}%` : '';
      const elapsedMs = safeElapsedMs(now, m.startedAt, view.since);
      const detail = [
        `${m.phaseLabel}${pct}`,
        m.detail || undefined,
        elapsedMs !== null ? formatGap(elapsedMs) : undefined,
        m.reason || undefined,
      ]
        .filter(Boolean)
        .join(' · ');
      return {
        dot: 'connecting',
        latency: `migrating${pct}`,
        title: detail,
        down: false,
      };
    }
    if (view.kind === 'incompatible') {
      return {
        dot: view.refused ? 'failed' : 'waiting',
        latency: view.refused ? 'refused' : 'needs update',
        title:
          view.error ||
          (view.refused ? `${name} refused this host link` : `${name} needs a River Pilot update`),
        down: true,
      };
    }
    const down = view.kind === 'reconnecting' || view.kind === 'offline';
    const error = state?.state === 'reconnecting' && state.error ? ` · ${state.error}` : '';
    const live =
      view.kind === 'live' ? (view.rttMs !== undefined ? `${view.rttMs} ms` : 'connected') : '';
    return {
      dot: down ? 'failed' : view.kind === 'live' ? 'connected' : 'connecting',
      latency: down
        ? 'unreachable'
        : view.kind === 'live'
          ? pending
            ? `${live} · stats pending`
            : live
          : view.kind,
      title: down
        ? `offline since ${new Date(view.since).toLocaleTimeString()} · ${formatGap(now - Date.parse(view.since))}${error}`
        : pending?.error,
      down,
    };
  };
  const rows = [
    {
      key: `self:${hosts.self.id}`,
      name: hosts.self.name,
      ...(hub && hub.state !== 'local'
        ? describe(hub, hosts.self.name)
        : { dot: 'connected', latency: 'localhost', title: undefined, down: false }),
      counts: counts(hosts.self.id),
    },
    ...[
      ...hosts.config.hosts.map((entry) => ({
        key: `config:${entry.name}`,
        name: entry.name,
        link: hosts.hosts.find((candidate) => candidate.name === entry.name),
      })),
      ...hosts.hosts.flatMap((link) =>
        link.id &&
        link.state === 'connected' &&
        !hosts.config.hosts.some((entry) => entry.name === link.name)
          ? [{ key: `host:${link.id}`, name: link.name, link }]
          : [],
      ),
    ].map((entry) => {
      const link = entry.link;
      const pending = unreachable.find((host) =>
        host.host && link?.id ? host.host === link.id : host.name === entry.name,
      );
      return {
        key: entry.key,
        name: entry.name,
        ...describe(link ? linkState(link) : null, entry.name, pending),
        counts: link?.id ? counts(link.id) : { running: 0, idle: 0, waiting: 0, total: 0 },
      };
    }),
    ...unlinked.map((id) => {
      const link = hosts.hosts.find((candidate) => candidate.id === id);
      const reported = unreachable.find(
        (host) => (host.host ?? hosts.hosts.find((link) => link.name === host.name)?.id) === id,
      );
      return {
        key: `host:${id}`,
        name: link?.name ?? id.slice(0, 8),
        dot: 'failed',
        latency: 'unreachable',
        title: reported?.error ?? 'not linked to this daemon',
        down: true,
        counts: counts(id),
      };
    }),
  ];
  return (
    <section className="hosts-block" aria-label="Hosts">
      {heading && (
        <SectionHeading
          label="Hosts"
          count={rows.length}
          expanded={expanded}
          setExpanded={setExpanded}
        >
          {!expanded &&
            rows.map((row) => (
              <span key={row.key} className={`status-dot ${row.dot}`} title={row.name} />
            ))}
        </SectionHeading>
      )}
      {expanded && (
        <table className="status-hosts">
          <thead>
            <tr>
              <th scope="col">Host</th>
              <th scope="col">Latency</th>
              <th scope="col">Running</th>
              <th scope="col">Idle</th>
              <th scope="col">Waiting</th>
              <th scope="col">Threads</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.key} data-host={row.name} className={row.down ? 'down' : undefined}>
                <td title={row.name}>
                  <span className="status-hosts-host">
                    <span className={`status-dot ${row.dot}`} aria-hidden="true" />
                    <span className="truncated">{row.name}</span>
                  </span>
                </td>
                <td title={row.title}>{row.latency}</td>
                <td>{row.counts.running}</td>
                <td>{row.counts.idle}</td>
                <td>{row.counts.waiting}</td>
                <td>{row.counts.total}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
});
