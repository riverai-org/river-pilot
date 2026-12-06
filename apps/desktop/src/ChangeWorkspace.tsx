import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { openFileDialog } from './fileDialog';
import { workflow } from './api';
import { useAfterConfirmed } from './afterConfirmed';
import { actionFailure } from './provisional';
import { hostName, isLocal } from './hosts';
import { onBackdropClick, useEscape } from './hooks';
import type { Thread } from './types';
import { workspacePath } from './workspace';

export function workspaceChangeBlocked(thread: Thread): boolean {
  return (
    thread.setup?.state === 'preparing' ||
    !!thread.compacting ||
    !!thread.runningTools?.length ||
    ['running', 'waiting', 'delegating'].includes(thread.status)
  );
}

export function ChangeWorkspace({ thread, close }: { thread: Thread; close(): void }) {
  const attachedHost = isLocal(thread) ? '' : hostName(thread);
  const [cwd, setCwd] = useState(thread.cwd);
  const [pending, setPending] = useState<'browse' | 'bind'>();
  const [error, setError] = useState('');
  const inFlight = useRef(false);
  const active = useRef(true);
  const blocked = workspaceChangeBlocked(thread);
  // Before the bind is sent, while the thread is still being created, the dialog can be dismissed.
  const { waiting, run } = useAfterConfirmed();
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);
  const dismiss = () => {
    if (!inFlight.current) close();
  };
  useEscape(true, dismiss);

  async function browse() {
    if (inFlight.current || attachedHost) return;
    inFlight.current = true;
    setPending('browse');
    setError('');
    try {
      const path = await openFileDialog({
        directory: true,
        multiple: false,
        defaultPath: cwd || undefined,
        title: 'Choose workspace',
      });
      if (active.current && path) setCwd(path);
    } catch (error) {
      if (active.current) setError(String(error));
    } finally {
      inFlight.current = false;
      if (active.current) setPending(undefined);
    }
  }

  async function bind() {
    if (inFlight.current || waiting || blocked || !cwd.trim()) return;
    setError('');
    try {
      // A thread still being created is bound once its host has it.
      const ran = await run([thread.id], async () => {
        inFlight.current = true;
        setPending('bind');
        try {
          await workflow(thread.id, 'bind', { cwd: cwd.trim() });
        } finally {
          inFlight.current = false;
          if (active.current) setPending(undefined);
        }
      });
      if (ran && active.current) close();
    } catch (error) {
      if (active.current) setError(actionFailure(error));
    }
  }

  return createPortal(
    <div className="modal-backdrop" onClick={(event) => onBackdropClick(dismiss)(event)}>
      <form
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-label="Change workspace"
        onSubmit={(event) => {
          event.preventDefault();
          void bind();
        }}
      >
        <h2>Change workspace</h2>
        <p className="muted">Keep this thread’s conversation and history. Files are not copied.</p>
        <p className="muted">
          Setup runs in the background. The current workspace stays until it is ready.
        </p>
        <p className="muted">Current: {workspacePath(thread)}</p>
        <label>
          Workspace
          <div className="row">
            <input
              autoFocus
              aria-label="Workspace"
              value={cwd}
              required
              disabled={!!pending}
              placeholder="/path/to/workspace"
              onChange={(event) => setCwd(event.target.value)}
            />
            <button
              type="button"
              disabled={!!pending || !!attachedHost}
              title={
                attachedHost
                  ? `Type a path on ${attachedHost}; this picker browses this computer`
                  : undefined
              }
              onClick={() => {
                void browse();
              }}
            >
              Browse
            </button>
          </div>
        </label>
        {blocked && (
          <p role="status">Wait for this thread to finish before changing its workspace.</p>
        )}
        {pending && (
          <p role="status">
            {pending === 'browse' ? 'Choosing a local folder…' : 'Changing workspace…'}
          </p>
        )}
        {waiting && <p role="status">Waiting for the new thread…</p>}
        {error && <p role="alert">{error}</p>}
        <div className="actions">
          <button type="button" disabled={!!pending} onClick={dismiss}>
            Cancel
          </button>
          <button
            className="primary"
            type="submit"
            disabled={!!pending || waiting || blocked || !cwd.trim()}
          >
            Change workspace
          </button>
        </div>
      </form>
    </div>,
    document.body,
  );
}
