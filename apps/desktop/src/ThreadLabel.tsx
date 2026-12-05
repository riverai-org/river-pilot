import type { ReactNode } from 'react';
import {
  activeThreadBadges,
  activeThreadFlags,
  pendingThreadFlagTooltip,
  type ExtensionThreadBadge,
  type ExtensionThreadFlag,
  type ThreadBadgeInput,
} from './extensions';
import type { Thread, Warp } from './types';
import { warpAccent } from './warpStyle';

export const DELEGATE_TOOLTIP = 'Acts for you · carries your authorization';

export function DelegateMark({
  size = 12,
  label,
  tooltip,
  focusable,
  className,
}: {
  size?: number;
  label?: string;
  tooltip?: string;
  focusable?: boolean;
  className?: string;
}) {
  return (
    <svg
      className={className}
      viewBox="0 0 16 16"
      width={size}
      height={size}
      fill="currentColor"
      {...(label ? { role: 'img', 'aria-label': label } : { 'aria-hidden': true })}
      data-tooltip={tooltip}
      data-tauri-drag-region={tooltip ? 'false' : undefined}
      tabIndex={focusable ? 0 : undefined}
    >
      <path
        d="M6.3 5.2 5.5 .5 8 2.7 10.5 .5 9.7 5.2Q8 4.4 6.3 5.2Z
           M10.2 5.6 14.3 3.3 13 6.4 15.9 8.1 11.2 8.7Q11.4 6.9 10.2 5.6Z
           M11 9.3 14.4 12.6 11.1 12.3 10.4 15.5 8.3 11.3Q10.1 10.9 11 9.3Z
           M7.7 11.3 5.6 15.5 4.9 12.3 1.6 12.6 5 9.3Q5.9 10.9 7.7 11.3Z
           M4.8 8.7 .1 8.1 3 6.4 1.7 3.3 5.8 5.6Q4.6 6.9 4.8 8.7Z"
      />
      <circle cx="8" cy="8" r="2.2" />
    </svg>
  );
}

export function ThreadFlagMark({
  flag,
  size = 12,
  focusable,
  className,
  pending,
}: {
  flag: ExtensionThreadFlag;
  size?: number;
  focusable?: boolean;
  className?: string;
  pending?: boolean;
}) {
  const classes = [className, pending ? 'flag-pending' : undefined].filter(Boolean).join(' ');
  return (
    <svg
      className={classes || undefined}
      viewBox={flag.icon.viewBox}
      width={size}
      height={size}
      fill="currentColor"
      fillRule="evenodd"
      role="img"
      aria-label={pending ? `${flag.label} (applying)` : flag.label}
      data-pending={pending ? 'true' : undefined}
      data-tooltip={pending ? pendingThreadFlagTooltip(flag) : flag.tooltip}
      data-tauri-drag-region="false"
      tabIndex={focusable ? 0 : undefined}
    >
      {flag.icon.paths.map((d, index) => (
        <path key={index} d={d} />
      ))}
    </svg>
  );
}

export function ThreadFlagMarks({
  flags,
  pendingFlags,
  size = 12,
  focusable,
  className,
}: {
  flags?: readonly string[];
  pendingFlags?: ReadonlySet<string>;
  size?: number;
  focusable?: boolean;
  className?: string;
}) {
  const active = activeThreadFlags(flags);
  if (!active.length) return null;
  return (
    <>
      {active.map((flag) => (
        <ThreadFlagMark
          key={flag.id}
          flag={flag}
          size={size}
          focusable={focusable}
          className={className}
          pending={pendingFlags?.has(flag.id)}
        />
      ))}
    </>
  );
}

export function ThreadBadgeMark({
  badge,
  size = 12,
  focusable,
  className,
}: {
  badge: ExtensionThreadBadge;
  size?: number;
  focusable?: boolean;
  className?: string;
}) {
  return (
    <svg
      className={className}
      viewBox={badge.icon.viewBox}
      width={size}
      height={size}
      fill="currentColor"
      fillRule="evenodd"
      role="img"
      aria-label={badge.label}
      data-tooltip={badge.tooltip}
      data-tauri-drag-region="false"
      tabIndex={focusable ? 0 : undefined}
    >
      {badge.icon.paths.map((d, index) => (
        <path key={index} d={d} />
      ))}
    </svg>
  );
}

export function ThreadBadgeMarks({
  thread,
  size = 12,
  focusable,
  className,
}: {
  thread: ThreadBadgeInput | null | undefined;
  size?: number;
  focusable?: boolean;
  className?: string;
}) {
  const badges = activeThreadBadges(thread);
  if (!badges.length) return null;
  return (
    <>
      {badges.map((badge) => (
        <ThreadBadgeMark
          key={badge.id}
          badge={badge}
          size={size}
          focusable={focusable}
          className={className}
        />
      ))}
    </>
  );
}

export function ThreadLabel({
  thread,
  warp,
  pendingFlags,
  children,
}: {
  thread: Thread;
  warp?: Warp;
  pendingFlags?: ReadonlySet<string>;
  children?: ReactNode;
}) {
  return (
    <span className="thread-label">
      {children ?? <strong className={thread.untitled ? 'untitled' : ''}>{thread.title}</strong>}
      {thread.delegate && (
        <DelegateMark
          className="thread-delegate"
          label="Acts for you"
          tooltip={DELEGATE_TOOLTIP}
        />
      )}
      <ThreadFlagMarks
        flags={thread.flags}
        pendingFlags={pendingFlags}
        size={12}
        className="thread-flag-mark"
      />
      <ThreadBadgeMarks thread={thread} size={12} className="thread-flag-mark" />
      {warp && (
        <span className="thread-warp-name" style={{ color: warpAccent(warp) }}>
          {warp.name}
        </span>
      )}
    </span>
  );
}

/** The warp's name ahead of a thread's title where the title stands alone, so
    threads that share a name in different warps can be told apart. */
export function TitleWarp({ warp }: { warp?: Warp }) {
  if (!warp) return null;
  return (
    <>
      <span className="title-warp" style={{ color: warpAccent(warp) }}>
        {warp.name}
      </span>
      <span className="title-warp-separator" aria-hidden="true">
        :
      </span>
    </>
  );
}
