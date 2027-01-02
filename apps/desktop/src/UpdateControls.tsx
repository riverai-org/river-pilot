import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { flushDrafts } from './composerDrafts';
import { useEscape } from './hooks';
import { saveBeforeExit } from './quit';
import { useRestartSequence } from './restartSequence';
import { backgroundFailure, useBackgroundFailure } from './updateFailure';
import {
  activeUpdateChannel,
  failureTitles,
  hostRunning,
  installReviewedUpdate,
  type UpdateChannel,
  type UpdateStatus,
} from './updateInstall';
import { listenHere } from './windowEvents';

export function useUpdates() {
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const statusRef = useRef<UpdateStatus | null>(null);
  useEffect(() => {
    statusRef.current = status;
  }, [status]);
  const [open, setOpen] = useState(false);
  const [installPhase, setRestartPhase] = useState<'saving' | 'installing' | null>(null);
  const cancelSaving = useRef<AbortController | null>(null);
  /** The status bar's restart (`restartSequence.ts`), which waits for running turns. */
  const restart = useRestartSequence({ status, setOpen });
  const step = restart.sequence?.step;
  /** Where a restart stands, by the dialog's `install` or the status bar's sequence. */
  const restartPhase =
    installPhase ?? (step === 'saving' ? 'saving' : step === 'applying' ? 'installing' : null);
  const phase = restartPhase ? 'installing' : (status?.phase ?? 'idle');
  const progress = status?.total
    ? Math.min(100, Math.floor((status.received / status.total) * 100))
    : null;
  const [error, setError] = useState('');
  const operation = useRef(false);
  const [pending, setPending] = useState(false);
  const [changingChannel, setChangingChannel] = useState(false);
  const [checkRequested, setCheckRequested] = useState(false);
  /** Whether the host's last status had a check under way. */
  const checkRunning = useRef(false);
  /** How many checks the host ran that this window saw end without a background failure. */
  const [checksPassed, setChecksPassed] = useState(0);
  /** The background failure the status bar shows, and its dismissal (`updateFailure.ts`). */
  const failure = useBackgroundFailure(status, checksPassed, restartPhase === 'installing');
  // A live restart sequence is the only owner of a restart: nothing else
  // checks, switches channels or installs meanwhile (`restartSequence.ts`).
  const busy = pending || (phase !== 'idle' && phase !== 'ready') || !!restart.sequence;
  /**
   * Checks the channel now, in the update dialog: a check the host refuses,
   * or one that ran and failed, says why there.
   */
  const check = useCallback(async () => {
    setOpen(true);
    if (statusRef.current?.renamedInstance || statusRef.current?.packageManager) return;
    if (operation.current) return;
    operation.current = true;
    setPending(true);
    setCheckRequested(true);
    setError('');
    try {
      setStatus(await invoke<UpdateStatus>('check_update'));
    } catch (error) {
      setError(String(error));
    } finally {
      operation.current = false;
      setPending(false);
    }
  }, []);

  /** The older build the user confirmed going back to, while it is staged. */
  const [goingBack, setGoingBack] = useState<string | null>(null);
  /**
   * Stages the selected channel's build, older than this one, once the
   * user confirmed going back to it (`go_back_update`). Like any update, it
   * installs only on Restart.
   */
  const goBack = async (buildId: string) => {
    if (operation.current || busy) return;
    operation.current = true;
    setPending(true);
    setGoingBack(buildId);
    setError('');
    try {
      setStatus(await invoke<UpdateStatus>('go_back_update', { buildId }));
    } catch (error) {
      setError(String(error));
    } finally {
      operation.current = false;
      setPending(false);
      setGoingBack(null);
    }
  };

  /** Cancels the go-back the user confirmed, keeping this build (`cancel_go_back`). */
  const cancelGoBack = async () => {
    if (operation.current || busy) return;
    operation.current = true;
    setPending(true);
    setError('');
    try {
      setStatus(await invoke<UpdateStatus>('cancel_go_back'));
    } catch (error) {
      setError(String(error));
    } finally {
      operation.current = false;
      setPending(false);
    }
  };

  const setChannel = async (channel: UpdateChannel) => {
    if (!status || operation.current || busy || channel === activeUpdateChannel(status)) return;
    operation.current = true;
    setPending(true);
    setChangingChannel(true);
    setCheckRequested(false);
    setError('');
    setStatus({
      ...status,
      available: null,
      behind: null,
      phase: 'idle',
      received: 0,
      total: null,
      error: null,
    });
    try {
      setStatus(await invoke<UpdateStatus>('set_update_channel', { channel }));
    } catch (error) {
      setError(String(error));
    } finally {
      operation.current = false;
      setPending(false);
      setChangingChannel(false);
    }
  };

  useEffect(() => {
    let disposed = false;
    let generation = 0;
    const listeners = [
      listen<UpdateStatus>('river-pilot-update', ({ payload }) => {
        generation++;
        // Counted per event, as the host sends them, so a check is seen to
        // end, and how, however React batches the renders: a check that
        // passed and the next one that failed may land in one render.
        const running = hostRunning(payload);
        if (checkRunning.current && !running && !backgroundFailure(payload))
          setChecksPassed((passed) => passed + 1);
        checkRunning.current = running;
        setStatus(payload);
      }),
      listenHere('river-pilot-check-update', () => void check()),
      listen<{ received: number; total: number | null }>(
        'river-pilot-update-progress',
        ({ payload }) => {
          setStatus((current) => current && { ...current, ...payload });
        },
      ),
    ];
    void Promise.all(listeners)
      .then(async () => {
        if (disposed) return;
        const before = generation;
        const status = await invoke<UpdateStatus>('update_status');
        if (!disposed && before === generation) {
          // A check under way when the window loaded ends through the events.
          checkRunning.current = hostRunning(status);
          setStatus(status);
        }
      })
      .catch((error: unknown) => {
        if (!disposed) setError(String(error));
      });
    return () => {
      disposed = true;
      for (const listener of listeners) void listener.then((stop) => stop()).catch(() => {});
    };
  }, [check]);

  /**
   * Closes the update dialog. Once a restart is applying nothing closes it,
   * so no draft is typed that the restart would lose. Before then, closing
   * it during the status bar's restart sequence is that sequence's Cancel,
   * the same one the status bar's × runs (`restartSequence.ts`).
   */
  const dismiss = () => {
    if (restartPhase === 'installing') return;
    if (restart.sequence) restart.cancel();
    cancelSaving.current?.abort();
    setOpen(false);
  };

  /**
   * The update dialog's Restart: saves drafts and restarts now, interrupting
   * running turns, as the dialog says. The status bar's one control runs the
   * restart sequence instead, which waits for them (`restartSequence.ts`).
   */
  const install = async () => {
    if (!status || status.phase !== 'ready' || operation.current || busy) return;
    operation.current = true;
    const controller = new AbortController();
    cancelSaving.current = controller;
    setError('');
    setRestartPhase('saving');
    try {
      await installReviewedUpdate(
        status,
        {
          flush: () => saveBeforeExit(flushDrafts),
          install: (buildId, channel) => {
            cancelSaving.current = null;
            setRestartPhase('installing');
            return invoke('install_update', { buildId, channel });
          },
        },
        controller.signal,
      );
    } catch (error) {
      if (!controller.signal.aborted) setError(String(error));
      setRestartPhase(null);
      cancelSaving.current = null;
      operation.current = false;
    }
  };

  return {
    status,
    failure,
    open,
    setOpen,
    dismiss,
    saving: restartPhase === 'saving',
    phase,
    progress,
    busy,
    changingChannel,
    checking: (pending && !changingChannel && !goingBack) || phase === 'checking',
    goingBack,
    checked: checkRequested && !busy && phase === 'idle' && !error && !status?.error,
    error: error || status?.error || '',
    check,
    setChannel,
    goBack,
    cancelGoBack,
    install,
    restart,
  };
}

export type Updates = ReturnType<typeof useUpdates>;

export function UpdateDialog({ updates }: { updates: Updates }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const { status, phase, progress, error, busy, changingChannel, saving } = updates;
  const restarting = phase === 'installing' && !saving;
  const development = status?.development || status?.installedChannel === 'dev';
  const renamed = !!status?.renamedInstance;
  const packageManager = status?.packageManager ?? null;
  const managedExternally = renamed || !!packageManager;
  const appName = status?.instanceName ?? 'River Pilot';
  const available = managedExternally ? null : status?.available;
  /** The channel's build, older than this one, that River Pilot stays ahead of. */
  const behind = !available && !development && !managedExternally ? status?.behind : null;
  const activeChannel = activeUpdateChannel(status);
  const channelName = activeChannel === 'main' ? 'Main' : 'Release';
  /** The older build the user asked to go back to, until they confirm or cancel. */
  const [backAsked, setBackAsked] = useState<string | null>(null);
  const confirmingBack = !!behind && backAsked === behind.buildId && !busy;
  /** What failed, when the error shown is the host's own: the status bar's Update failed opens this. */
  const failed = status?.error && error === status.error && status.failed;
  useEscape(true, updates.dismiss);
  // Opened and closed in the commit itself: closing returns focus to where
  // the dialog opened, and when that is the status bar's update control, the
  // control decides where it goes within the same commit (`KeepFocus` in
  // StatusUpdate.tsx), never a moment after it.
  useLayoutEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  return (
    <dialog
      ref={dialog}
      className="modal update-dialog"
      aria-labelledby="update-title"
      aria-busy={saving || restarting}
      onCancel={(event) => {
        event.preventDefault();
        updates.dismiss();
      }}
    >
      <h2 id="update-title">
        {available ? `${appName} ${available.buildId}` : `${appName} updates`}
      </h2>
      {status && <p className="muted">Installed build: {status.currentBuildId}</p>}
      <label>
        Update channel{' '}
        <select
          aria-label="Update channel"
          aria-describedby="update-channel-description"
          value={activeChannel}
          disabled={!status || busy || status.clientOnly || managedExternally}
          onChange={(event) => void updates.setChannel(event.target.value as UpdateChannel)}
        >
          <option value="release">Release</option>
          <option value="main">Main</option>
        </select>
      </label>
      <p id="update-channel-description" className="muted">
        Release tracks published releases. Main tracks automatically published main builds.
      </p>
      {changingChannel && <p role="status">Saving update channel…</p>}
      {available?.notes && <pre className="update-notes">{available.notes}</pre>}
      {available?.back ? (
        <p>
          River Pilot goes back to this older build when you choose Restart, and updates again once
          the {channelName} channel has a newer build. Restarting interrupts active turns and saves
          pending prompt text.
        </p>
      ) : available ? (
        <p>
          The update prepares in the background. Keep working until you choose Restart. Restarting
          interrupts active turns and saves pending prompt text. If the new build fails to start,
          River Pilot restores this one.
        </p>
      ) : confirmingBack && status ? (
        <p className="update-back-confirm">
          This goes back to {behind.buildId}, an older build than the {status.currentBuildId} you
          run. River Pilot downloads it now and switches to it only when you choose Restart.
        </p>
      ) : (
        <p role="status">
          {renamed
            ? `Updates are disabled on this renamed side-by-side instance (“${appName}”) so it won’t overwrite the main River Pilot installation.`
            : packageManager
              ? `Managed by system package manager (${packageManager}). Install newer releases using your system package manager.`
              : status?.clientOnly
              ? 'This client-only window does not manage updates. Update its app copy and daemon separately.'
              : development
                ? 'Development builds can save an update channel but do not install updates. Install a signed River Pilot build to use automatic updates.'
                : updates.goingBack
                  ? `Getting ${updates.goingBack} ready…`
                  : updates.checking
                    ? 'Checking for updates…'
                    : error
                      ? `${failed ? failureTitles[failed] : 'Could not complete the update request'}.`
                      : behind && status
                        ? `The ${channelName} channel's newest build, ${behind.buildId}, is older than this one. River Pilot stays on ${status.currentBuildId} and updates once the channel has a newer build.`
                        : updates.checked && status
                          ? `Already at the latest version: ${status.currentBuildId} (${channelName}).`
                          : 'Check for updates on the selected channel.'}
        </p>
      )}
      {phase === 'downloading' && (
        <p role="status">
          Downloading and verifying update{progress === null ? '…' : ` · ${progress}%`}
        </p>
      )}
      {phase === 'staging' && <p role="status">Preparing update in the background…</p>}
      {!managedExternally && phase === 'ready' && <p role="status">Ready to restart.</p>}
      {saving && <p role="status">Saving work… Closing this window cancels the restart.</p>}
      {restarting && <p role="status">Restarting…</p>}
      {!managedExternally && error && <p role="alert">{error}</p>}
      {confirmingBack ? (
        <div className="update-actions">
          <button onClick={() => setBackAsked(null)}>Cancel</button>
          <button
            className="primary"
            onClick={() => {
              setBackAsked(null);
              void updates.goBack(behind.buildId);
            }}
          >
            Go back to {behind.buildId}
          </button>
        </div>
      ) : (
        <div className="update-actions">
          <button onClick={updates.dismiss} disabled={restarting}>
            {saving ? 'Cancel restart' : restarting || !available ? 'Close' : 'Later'}
          </button>
          {/* A staged go-back asks one thing: go back on Restart, or stay. */}
          {!development && !status?.clientOnly && !managedExternally && !available?.back && (
            <button disabled={busy || !status} onClick={() => void updates.check()}>
              {error ? 'Retry' : 'Check for updates'}
            </button>
          )}
          {behind && (
            <button disabled={busy} onClick={() => setBackAsked(behind.buildId)}>
              Go back to {behind.buildId}…
            </button>
          )}
          {available?.back && (
            <button disabled={busy} onClick={() => void updates.cancelGoBack()}>
              Stay on this build
            </button>
          )}
          {available && (
            <button
              className="primary"
              disabled={phase !== 'ready' || busy || development}
              onClick={() => void updates.install()}
            >
              Restart
            </button>
          )}
        </div>
      )}
    </dialog>
  );
}
