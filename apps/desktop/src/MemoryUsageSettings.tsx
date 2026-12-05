import { useContext, useEffect, useState } from 'react';
import { backend } from './api';
import { DaemonCapabilities } from './hooks';
import { useHosts } from './hosts';
import { report } from './report';
import { localTimestamp } from './Timestamp';
import type { MemoryReading, ProcessMemory } from './types';

/** The daemon capability `process_memory` needs. */
export const PROCESS_MEMORY = 'process_memory';

/** How often an open Settings reads each daemon's memory again. */
export const MEMORY_POLL_MS = 60_000;

/** `bytes` in the largest binary unit that keeps it at or above one. */
export function formatBytes(bytes: number) {
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit === 0 || value >= 100 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

/**
 * What a daemon holds in RAM: its physical footprint where it reports one
 * (macOS, whose resident size keeps pages the allocator already freed),
 * else its resident size.
 */
const inRam = (reading: MemoryReading) => reading.footprintBytes ?? reading.rssBytes;

/**
 * The machine's RAM and swap, as one track the bar draws: this daemon's
 * memory in RAM, its swapped-out memory, what everything else uses, and
 * what is free. Each daemon share is capped at what the machine reports in
 * use, since part of a daemon's resident memory can be cache the system
 * counts as available.
 */
export function memoryBar({ now, machine }: ProcessMemory) {
  const capacity = machine.totalBytes + machine.swapTotalBytes;
  const ramUsed = Math.max(machine.totalBytes - machine.availableBytes, 0);
  const swapUsed = Math.max(machine.swapTotalBytes - machine.swapFreeBytes, 0);
  const ram = Math.min(inRam(now), ramUsed);
  const swap = Math.min(now.swapBytes ?? 0, swapUsed);
  const other = ramUsed + swapUsed - ram - swap;
  return {
    capacity,
    segments: [
      { key: 'river-pilot-ram', bytes: ram, share: ram / capacity },
      { key: 'river-pilot-swap', bytes: swap, share: swap / capacity },
      { key: 'other', bytes: other, share: other / capacity },
    ],
  };
}

interface Daemon {
  key: string;
  name: string;
  /** A linked host's id; absent for this window's own daemon. */
  host?: string;
}

/**
 * Memory each River Pilot daemon holds, for this window's daemon and every
 * linked host whose daemon reports it. A linked host's calls go through
 * this window's daemon, so they need it to report memory too.
 */
export function MemoryUsageSettings() {
  const capabilities = useContext(DaemonCapabilities);
  const hosts = useHosts();
  const reports = capabilities.includes(PROCESS_MEMORY);
  const daemons: Daemon[] = reports
    ? [
        { key: 'self', name: hosts.self.name || 'This computer' },
        ...hosts.hosts.flatMap((link) =>
          link.id &&
          link.state === 'connected' &&
          link.daemon?.capabilities?.includes(PROCESS_MEMORY)
            ? [{ key: link.id, name: link.name, host: link.id }]
            : [],
        ),
      ]
    : [];
  return (
    <div className="memory-usage">
      <p className="muted">How much of each computer’s RAM and swap River Pilot uses.</p>
      {daemons.map((daemon) => (
        <DaemonMemory key={daemon.key} daemon={daemon} />
      ))}
      {!reports && (
        <p className="muted">This River Pilot’s daemon does not report its memory. Update River Pilot.</p>
      )}
    </div>
  );
}

function DaemonMemory({ daemon }: { daemon: Daemon }) {
  const [memory, setMemory] = useState<ProcessMemory | null>(null);
  const [unreadable, setUnreadable] = useState(false);
  useEffect(() => {
    let live = true;
    const read = () =>
      void backend<ProcessMemory>('process_memory', daemon.host ? { host: daemon.host } : {})
        .then((loaded) => {
          if (!live) return;
          setMemory(loaded);
          setUnreadable(false);
        })
        .catch((failure: unknown) => {
          if (!live) return;
          setUnreadable(true);
          void report(failure);
        });
    read();
    const tick = window.setInterval(read, MEMORY_POLL_MS);
    return () => {
      live = false;
      window.clearInterval(tick);
    };
  }, [daemon.host]);
  const bar = memory ? memoryBar(memory) : null;
  return (
    <div className="memory-usage-daemon" data-setting-part>
      <strong>{daemon.name}</strong>
      {memory && bar ? (
        <>
          <div className="memory-bar" aria-hidden="true">
            {bar.segments.map((segment) => (
              <span
                key={segment.key}
                className={`memory-${segment.key}`}
                style={{ width: `${segment.share * 100}%` }}
              />
            ))}
          </div>
          <div className="memory-legend" role="status">
            <span>
              <i className="memory-swatch memory-river-pilot-ram" />
              River Pilot in RAM {formatBytes(inRam(memory.now))}
            </span>
            {memory.now.swapBytes !== undefined && (
              <span>
                <i className="memory-swatch memory-river-pilot-swap" />
                River Pilot in swap {formatBytes(memory.now.swapBytes)}
              </span>
            )}
            <span>
              <i className="memory-swatch memory-other" />
              Other {formatBytes(bar.segments[2].bytes)}
            </span>
          </div>
          <span className="muted">
            Free: {formatBytes(memory.machine.availableBytes)} of{' '}
            {formatBytes(memory.machine.totalBytes)} RAM
            {memory.machine.swapTotalBytes > 0 &&
              `, ${formatBytes(memory.machine.swapFreeBytes)} of ${formatBytes(memory.machine.swapTotalBytes)} swap`}
          </span>
          {unreadable && (
            <span className="muted">
              Could not read it again; this is from {localTimestamp(memory.now.at) ?? memory.now.at}
              .
            </span>
          )}
        </>
      ) : (
        <span className="muted">
          {unreadable ? 'Could not read this daemon’s memory.' : 'Reading memory…'}
        </span>
      )}
    </div>
  );
}
