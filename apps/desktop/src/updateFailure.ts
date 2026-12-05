import { useEffect, useState } from 'react';
import { failureTitles, hostRunning, type UpdateStatus } from './updateInstall';

/** Where a dismissed update failure is kept, so a relaunch does not show it again. */
export const FAILURE_DISMISSED = 'river-pilot-update-failure-dismissed';

function readDismissed() {
  try {
    return localStorage.getItem(FAILURE_DISMISSED);
  } catch {
    return null;
  }
}

function writeDismissed(error: string | null) {
  try {
    if (error === null) localStorage.removeItem(FAILURE_DISMISSED);
    else localStorage.setItem(FAILURE_DISMISSED, error);
  } catch {
    // Storage may be unavailable; the dismissal then lasts until the window reloads.
  }
}

/** A background failure: what failed, and the error. */
interface Failure {
  /** The kind and the error together: a dismissal is for this failure alone. */
  key: string;
  title: string;
  error: string;
}

function backgroundFailure(status: UpdateStatus | null): Failure | null {
  if (!status?.error || !status.failed || status.failed === 'restart' || status.development)
    return null;
  return {
    key: `${status.failed}\n${status.error}`,
    title: failureTitles[status.failed],
    error: status.error,
  };
}

/**
 * The background failure the status bar's update control shows, and its
 * dismissal, kept by `useUpdates`, which outlives the control: navigation
 * that rebuilds the status bar loses no check it saw end. A dismissal
 * hides that failure (its kind and error) until a check the window saw run
 * ends without one, or another failure comes (which ends it: should the
 * first come back, it shows again); it outlives a relaunch, so a laptop that
 * stays offline is not told again on every check. A relaunched window's
 * first status, before any check ran, says nothing about the network, so it
 * ends no dismissal. A check under way keeps the last result on screen
 * rather than blinking it away.
 */
export function useBackgroundFailure(status: UpdateStatus | null, checksEnded: number) {
  const failure = backgroundFailure(status);
  const [dismissed, setDismissed] = useState(readDismissed);
  /** The last settled failure, which a check under way leaves on screen. */
  const [last, setLast] = useState(failure);
  /** The checks seen to end that this has taken into account. */
  const [seen, setSeen] = useState(checksEnded);
  if (status && !hostRunning(status)) {
    if (last?.key !== failure?.key) setLast(failure);
    // Another failure ends the dismissal of the one before, so that one,
    // should it come back, shows again.
    if (failure && dismissed !== null && failure.key !== dismissed) setDismissed(null);
    if (seen !== checksEnded) {
      setSeen(checksEnded);
      if (!failure && dismissed !== null) setDismissed(null);
    }
  }
  useEffect(() => writeDismissed(dismissed), [dismissed]);
  return {
    shown: last && last.key !== dismissed ? last : null,
    dismiss: () => {
      if (last) setDismissed(last.key);
    },
  };
}
