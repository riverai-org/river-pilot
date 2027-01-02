import { useState } from 'react';
import { useOwnerSupports } from './HostChip';
import { fileHost, useHosts, type HostsState } from './hosts';
import { errorText } from './report';
import type { Thread } from './types';

/**
 * The threads `thread` can be put under, by title: its own warp and
 * section, the user's own, and neither `thread` nor a thread under it, with
 * every thread from it up on the same computer as `thread`. Only a thread
 * with no parent moves, and not one that acts for the user. The host may
 * still refuse a move (`Store::set_parent`); its reason shows in the menu.
 */
export function parentChoices(
  thread: Thread,
  threads: readonly Thread[],
  hosts?: HostsState,
): Thread[] {
  if (
    thread.parent ||
    thread.published ||
    thread.delegate ||
    thread.provisional ||
    thread.deleted ||
    !thread.warp ||
    thread.placement === 'retired'
  )
    return [];
  const host = fileHost(thread, hosts);
  const byId = new Map(threads.map((each) => [each.id, each]));
  // `candidate` or a thread above it is `thread`, or runs on another computer.
  const unusable = (candidate: Thread) => {
    const seen = new Set<string>();
    for (
      let each: Thread | undefined = candidate;
      each && !seen.has(each.id);
      each = each.parent ? byId.get(each.parent) : undefined
    ) {
      if (each.id === thread.id || fileHost(each, hosts) !== host) return true;
      seen.add(each.id);
    }
    return false;
  };
  return threads
    .filter(
      (candidate) =>
        candidate.warp === thread.warp &&
        candidate.placement === thread.placement &&
        !candidate.published &&
        !candidate.provisional &&
        !candidate.deleted &&
        !unusable(candidate),
    )
    .sort((a, b) => a.title.localeCompare(b.title));
}

/**
 * "Move under…" in a thread's menu: opens the threads it can go under, and
 * moves it under the one chosen. Shows nothing when the thread's computer
 * runs a River Pilot that cannot.
 */
export function MoveUnderMenu({
  thread,
  threads,
  allowedParents,
  move,
}: {
  thread: Thread;
  threads: readonly Thread[];
  allowedParents?: ReadonlySet<string>;
  move(parent: string): Promise<unknown>;
}) {
  const supported = useOwnerSupports(thread.host, 'set_parent');
  const allChoices = parentChoices(thread, threads, useHosts());
  const choices = allowedParents
    ? allChoices.filter((candidate) => allowedParents.has(candidate.id))
    : allChoices;
  const [open, setOpen] = useState(false);
  const [moving, setMoving] = useState(false);
  const [refused, setRefused] = useState<string>();
  if (!supported || !choices.length) return null;
  return (
    <div
      className="move-under-menu"
      // The menu stays open for a choice, and for the reason a move was refused.
      onClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        if (event.key !== 'Escape') event.stopPropagation();
      }}
    >
      <button
        role="menuitem"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        Move under… <span aria-hidden="true">{open ? '▾' : '▸'}</span>
      </button>
      {open && (
        <div role="menu" aria-label="Move under" className="move-under-options">
          {choices.map((parent) => (
            <button
              key={parent.id}
              role="menuitem"
              // Not `disabled`, which would drop focus out of the menu.
              aria-disabled={moving || undefined}
              onClick={() => {
                if (moving) return;
                setMoving(true);
                setRefused(undefined);
                move(parent.id)
                  .catch((error: unknown) => setRefused(errorText(error)))
                  .finally(() => setMoving(false));
              }}
            >
              {parent.title}
            </button>
          ))}
          {refused && (
            <p role="alert" className="move-under-refused">
              {refused}
            </p>
          )}
        </div>
      )}
    </div>
  );
}
