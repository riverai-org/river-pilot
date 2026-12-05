/**
 * The restart into a staged build that the status bar's Update client
 * starts (`StatusUpdate.tsx`): one explicit sequence, so no window between
 * its steps lets a turn start, a draft go unsaved, or a late reply restart
 * River Pilot.
 *
 *   idle → draining → waiting → saving → applying
 *
 * - **draining:** the host drains this machine's daemon, which then starts
 *   no new turn (`restart_drain`). It holds the drain for this sequence.
 * - **waiting:** the turns already running finish; the host counts them
 *   under the drain every `POLL_MS` (`restart_turns`).
 * - **saving:** with none left, the update dialog opens, modal, before any
 *   draft is saved, and every draft is flushed and confirmed
 *   (`saveBeforeExit`).
 * - **applying:** the host restarts under the drain (`install_update` with
 *   the sequence), through an installer that drains and counts again
 *   before this window quits. River Pilot restarts, or the step fails.
 *
 * Rules:
 * - **One owner.** Only this hook moves the sequence forward; everything
 *   else may only start it or leave it.
 * - **Leaving early.** The status bar's Cancel, or closing the dialog, at
 *   any step before applying is an explicit Cancel: the host lets go of the
 *   drain, so the daemon starts turns again, every draft stays, and the
 *   sequence is idle.
 * - **Once saving starts,** the dialog closes only through Cancel (Escape
 *   and its Cancel button both are). While applying, nothing closes it.
 * - **A late reply** from a step of an ended sequence changes nothing: each
 *   sequence has an id, and every reply is checked against the live one.
 * - **Any failure** returns to idle, letting go of the drain, with the error
 *   shown in the status bar; never on to applying.
 */
import { invoke } from '@tauri-apps/api/core';
import { useEffect, useEffectEvent, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { flushDrafts } from './composerDrafts';
import { saveBeforeExit } from './quit';
import { errorText, report } from './report';
import { stagedKey, type UpdateStatus } from './updateInstall';

/** How often the waiting step counts the turns under the drain. */
export const POLL_MS = 2_000;

export type RestartStep = 'draining' | 'waiting' | 'saving' | 'applying';

/** The live sequence: its step, the build it restarts into, and the turns it waits for. */
export interface RestartSequence {
  step: RestartStep;
  /** The staged build, by channel and build id (`stagedKey`). */
  key: string;
  turns: number;
}

/** Rejects with `signal`'s reason once it aborts, else settles as `work` does. */
function abortable<T>(work: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const abort = () => reject(signal.reason);
    signal.addEventListener('abort', abort, { once: true });
    work.then(resolve, reject).finally(() => signal.removeEventListener('abort', abort));
  });
}

let sequences = 0;

export function useRestartSequence({
  status,
  setOpen,
}: {
  status: UpdateStatus | null;
  setOpen: (open: boolean) => void;
}) {
  const [sequence, setSequence] = useState<RestartSequence | null>(null);
  const [failure, setFailure] = useState<{ key: string; error: string } | null>(null);
  /** The live sequence's id and step; 0 when idle. Replies are checked against it. */
  const live = useRef({ id: 0, step: null as RestartStep | null, key: '', opened: false });
  const timer = useRef<number | undefined>(undefined);
  const saving = useRef<AbortController | null>(null);

  const release = (id: number | null) =>
    void invoke('release_restart', { id }).catch((error: unknown) => report(error));

  /** Ends the live sequence `id`, if it is still live; returns whether it was. */
  const end = (id: number) => {
    if (!id || live.current.id !== id) return false;
    const { opened } = live.current;
    live.current = { id: 0, step: null, key: '', opened: false };
    window.clearTimeout(timer.current);
    saving.current?.abort(new Error('The restart was cancelled'));
    saving.current = null;
    release(id);
    setSequence(null);
    if (opened) setOpen(false);
    return true;
  };

  const fail = (id: number, key: string, error: unknown) => {
    if (end(id)) setFailure({ key, error: errorText(error) });
  };

  const enter = (step: RestartStep, key: string, turns = 0) => {
    live.current = { ...live.current, step };
    setSequence({ step, key, turns });
  };

  // A window that loads holds no sequence: let go of any drain an earlier
  // page of it held. Unmounting leaves the live sequence.
  const mounted = useEffectEvent(() => release(null));
  const unmounted = useEffectEvent(() => {
    if (live.current.step !== 'applying') end(live.current.id);
  });
  useEffect(() => {
    mounted();
    return () => unmounted();
  }, []);

  // A sequence is for the build it started for: once another is staged, or
  // none, it is left before it applies, and the new build needs its own
  // click. (The host refuses to apply any but the reviewed build too.)
  const key = stagedKey(status);
  const stale = useEffectEvent(() => {
    const { id, step, key: started } = live.current;
    if (id && step !== 'applying' && started !== key) end(id);
  });
  useEffect(() => {
    const check = window.setTimeout(stale);
    return () => window.clearTimeout(check);
  }, [key]);

  const wait = (id: number, key: string, turns: number, apply: () => Promise<void>) => {
    if (live.current.id !== id) return;
    if (turns > 0) {
      enter('waiting', key, turns);
      timer.current = window.setTimeout(() => {
        void invoke<number>('restart_turns', { id }).then(
          (left) => wait(id, key, left, apply),
          (error: unknown) => fail(id, key, error),
        );
      }, POLL_MS);
      return;
    }
    void save(id, key, apply);
  };

  const save = async (id: number, key: string, apply: () => Promise<void>) => {
    enter('saving', key);
    // The modal dialog takes the window's input before saving starts.
    live.current = { ...live.current, opened: true };
    flushSync(() => setOpen(true));
    const controller = new AbortController();
    saving.current = controller;
    try {
      await abortable(saveBeforeExit(flushDrafts), controller.signal);
    } catch (error) {
      fail(id, key, error);
      return;
    }
    if (live.current.id !== id) return;
    saving.current = null;
    enter('applying', key);
    try {
      await apply();
    } catch (error) {
      fail(id, key, error);
    }
  };

  /** Starts a sequence for the staged build, unless one is live. */
  const start = async () => {
    const staged = status?.development ? null : status?.available;
    const key = stagedKey(status);
    if (live.current.id || !staged || !key) return;
    const id = ++sequences;
    live.current = { id, step: 'draining', key, opened: false };
    setFailure(null);
    setSequence({ step: 'draining', key, turns: 0 });
    const build = { buildId: staged.buildId, channel: staged.channel ?? 'release' };
    const apply = () => invoke<void>('install_update', { ...build, sequence: id });
    let turns: number;
    try {
      turns = await invoke<number>('restart_drain', { id, ...build });
    } catch (error) {
      fail(id, key, error);
      return;
    }
    // Cancelled while draining: `end` let go of the drain already, or the
    // host takes no drain for a sequence it was told to release.
    if (live.current.id !== id) {
      release(id);
      return;
    }
    wait(id, key, turns, apply);
  };

  /** Leaves the live sequence before it applies: the status bar's Cancel, or closing the dialog. */
  const cancel = () => {
    if (live.current.step !== 'applying') end(live.current.id);
  };

  return {
    sequence,
    failure,
    start,
    cancel,
    clearFailure: () => setFailure(null),
  };
}
