import type { Status } from './types';

/**
 * A thread with a turn of its own in progress: an active turn or a running
 * tool. The status board's totals count the same.
 */
export const isRunning = (status: Status) => status === 'running';

/**
 * A thread with no turn of its own: idle, or delegating while its children
 * work. The status board's totals count the same.
 */
export const isIdle = (status: Status) => status === 'idle' || status === 'delegating';
