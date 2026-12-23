import { useContext, useId, type ButtonHTMLAttributes, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import { ThreadIndicator, threadIndicatorState } from './ThreadIndicator';
import { ThreadTooltip } from './ThreadTooltip';
import { waitingForLabel } from './ThreadWaits';
import { ThreadTitles } from './hooks';
import { Truncated } from './Truncated';
import { warpAccent } from './warpStyle';
import type { ActivityPart } from './types';
import { followThreadReference } from './ThreadReference';

/** The status board's thread chip: warp-colored edge, neutral `@title`, and the
 * full `ThreadTooltip`. An ancestor must call `useThreadTooltips`. */
export function ThreadChip({
  thread,
  style,
  onClick,
  ...button
}: { thread: ActivityPart } & ButtonHTMLAttributes<HTMLButtonElement>) {
  const tooltipId = useId();
  const titles = useContext(ThreadTitles);
  const warp = thread.warp ?? undefined;
  const indicator = thread.status && {
    status: thread.status,
    unread: false,
    nudge: { task: thread.openTask },
    waitingOn: waitingForLabel(thread, titles),
  };
  return (
    <>
      {createPortal(
        <ThreadTooltip
          id={tooltipId}
          thread={{ id: thread.id ?? '', title: thread.title ?? thread.label }}
          status={indicator ? threadIndicatorState(indicator).label : 'Unavailable'}
          statusIcon={indicator && <ThreadIndicator {...indicator} nativeTooltip={false} />}
          warp={warp ?? null}
        />,
        document.body,
      )}
      <button
        type="button"
        data-link-kind="thread"
        data-link-id={thread.id}
        {...button}
        onClick={(event) => followThreadReference(() => onClick?.(event))}
        className={`message-reference status-link status-link-thread${warp ? ' status-warp-cue' : ''}`}
        style={warp ? ({ ...style, '--warp': warpAccent(warp) } as CSSProperties) : style}
        aria-describedby={tooltipId}
      >
        <Truncated text={`@${thread.title ?? thread.label}`} title={null} />
      </button>
    </>
  );
}
