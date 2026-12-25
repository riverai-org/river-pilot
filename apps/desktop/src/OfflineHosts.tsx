import { memo, useEffect, useState } from 'react';
import { formatGap } from './HostChip';
import { hostMigration, useHosts } from './hosts';
import type { Thread } from './types';

/**
 * One line at the top of the thread list for each host that is down, only
 * while it lasts: its threads below stay readable from the replica.
 */
export const OfflineHosts = memo(function OfflineHosts({ threads }: { threads: Thread[] }) {
  const hosts = useHosts();
  const [now, setNow] = useState(() => Date.now());
  const down = hosts.hosts.filter(
    (link) => link.state === 'reconnecting' && link.since && !hostMigration(link),
  );
  useEffect(() => {
    if (!down.length) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [down.length]);
  if (!down.length) return null;
  return (
    <>
      {down.map((link) => {
        const count = threads.filter(
          (thread) => thread.host === link.id && thread.placement === 'active',
        ).length;
        return (
          <div className="offline-host" role="status" key={link.name} data-host={link.name}>
            <span className="status-dot failed" aria-hidden="true" />
            {link.name} offline since {new Date(link.since!).toLocaleTimeString()} ·{' '}
            {formatGap(now - Date.parse(link.since!))} · {count} thread{count === 1 ? '' : 's'} ·
            retrying
          </div>
        );
      })}
    </>
  );
});
