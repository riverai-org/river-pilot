import { hostOf, hostOffline, useHosts } from './hosts';
import type { Thread } from './types';

/** A stable hue per host name, so a host keeps its colour across launches. */
export function hostHue(name: string): number {
  let hash = 0;
  for (const char of name) hash = (hash * 31 + char.charCodeAt(0)) % 360;
  return (hash + 25) % 360;
}

/**
 * Where a thread runs, at a glance: a laptop for this machine, a server
 * for another host, in that host's colour. The default host's glyph fades
 * into the row so only exceptions stand out; an offline host's glyph is
 * struck through and its row dims.
 */
export function HostGlyph({ thread, size = 12 }: { thread: Pick<Thread, 'host'>; size?: number }) {
  const hosts = useHosts();
  if (hosts.config.hosts.length === 0) return null;
  const link = hostOf(thread, hosts);
  const local = link === null && (!thread.host || thread.host === hosts.self.id);
  const name = link?.name ?? (local ? hosts.self.name : (thread.host ?? '').slice(0, 8));
  const offline = hostOffline(link);
  const isDefault = (hosts.config.defaultHost || '') === (local ? '' : name);
  const title = offline ? `${name} offline` : `runs on ${name}`;
  return (
    <svg
      className={`host-glyph${isDefault ? ' default' : ''}${offline ? ' offline' : ''}`}
      style={local ? undefined : { color: `hsl(${hostHue(name)} 55% 45%)` }}
      viewBox="0 0 16 16"
      width={size}
      height={size}
      role="img"
      aria-label={title}
      data-host={name}
    >
      {local ? (
        <>
          <rect
            x="2.5"
            y="3.5"
            width="11"
            height="7"
            rx="1"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
          />
          <path d="M1 12.5h14" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
        </>
      ) : (
        <>
          <rect
            x="2.5"
            y="2.5"
            width="11"
            height="4.5"
            rx="1"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
          />
          <rect
            x="2.5"
            y="9"
            width="11"
            height="4.5"
            rx="1"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
          />
          <circle cx="5" cy="4.75" r="0.9" fill="currentColor" />
          <circle cx="5" cy="11.25" r="0.9" fill="currentColor" />
        </>
      )}
      {offline && (
        <path d="M2 14 14 2" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
      )}
    </svg>
  );
}
