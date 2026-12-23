import type { Status } from './types';

/** The six shapes a thread's state is drawn as. No two states share one, so a state reads without colour. */
export type ThreadShape = 'arc' | 'diamond' | 'dashed-ring' | 'dot' | 'ring' | 'square';

/** The colour that goes with a shape, by the name of its CSS variable. */
export type ShapeTone = 'text' | 'unread' | 'warning' | 'error' | 'muted' | 'subtle';

/** What the indicator knows about a thread: its status and the finer states derived from it. */
export interface ShapeInput {
  status: Status;
  unread: boolean;
  /** A turn is running and the thread is not asleep. */
  running: boolean;
  /** The thread's host stopped answering while a turn runs there. */
  silent: boolean;
  sleeping: boolean;
  /** A persistent thread with its tick armed. */
  armed: boolean;
  /** A persistent thread the user stopped. */
  paused: boolean;
  hasAlert: boolean;
  openTask: boolean;
  /** A delegated result waits for a review. */
  review: boolean;
  /** What the thread's subthreads are doing while it waits on them. */
  subthreads?: 'working' | 'blocked' | 'ready';
  /** The idle thread has work left that waits on someone else. */
  waits?: boolean;
}

export interface ShapeState {
  shape: ThreadShape;
  tone: ShapeTone;
  /** The finer state inside the shape, for tests and tools; the tooltip says it in words. */
  detail: string;
  /** Unread shows as a corner dot when the shape itself is not the unread dot. */
  unreadBadge: boolean;
}

/**
 * Maps every state the sidebar indicator handles onto one of six shapes:
 * arc for working, diamond for needs you, dashed ring for waiting or sleeping,
 * dot for unread, ring for idle, square for stopped or failed.
 */
export function threadShape(input: ShapeInput): ShapeState {
  const [shape, tone, detail] = shapeOf(input);
  // A working arc carries unread as a dot at its centre, not at the corner.
  return { shape, tone, detail, unreadBadge: input.unread && shape !== 'dot' && shape !== 'arc' };
}

function shapeOf({
  status,
  unread,
  running,
  silent,
  sleeping,
  armed,
  paused,
  hasAlert,
  openTask,
  review,
  subthreads,
  waits,
}: ShapeInput): [ThreadShape, ShapeTone, string] {
  if (hasAlert) return ['diamond', 'warning', 'alert'];
  // An open task waits on the nudge that brings the thread back.
  if (openTask) return ['dashed-ring', 'warning', 'open-task'];
  if (armed) return ['dashed-ring', 'muted', 'armed'];
  if (paused) return ['square', 'subtle', 'paused'];
  if (silent) return ['dashed-ring', 'warning', 'host-silent'];
  if (running) return ['arc', 'text', 'spinner'];
  if (sleeping) return ['dashed-ring', 'muted', 'sleep'];
  if (status === 'idle' && review) return ['dashed-ring', 'muted', 'review-wait'];
  if (status === 'delegating' || (status === 'idle' && subthreads))
    return ['dashed-ring', subthreads === 'blocked' ? 'warning' : 'muted', 'thread-wait'];
  if (status === 'idle' && waits) return ['dashed-ring', 'muted', 'wait'];
  if (status === 'idle') return unread ? ['dot', 'unread', 'idle'] : ['ring', 'subtle', 'idle'];
  if (status === 'waiting') return ['diamond', 'warning', 'question'];
  if (status === 'killed') return ['square', 'subtle', 'stopped'];
  // Failed or disconnected.
  return ['square', 'error', 'failure'];
}
