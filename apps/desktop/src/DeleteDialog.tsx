import { useEffect, useRef, useState } from 'react';
import { useAfterConfirmed } from './afterConfirmed';
import { useOwnerSupports } from './HostChip';
import { useEscape } from './hooks';
import type { Thread } from './types';

/** Whether the user may be offered Delete on `thread`: a retired top-level thread whose owner runs `delete_thread`. */
export function deletable(
  thread: Pick<Thread, 'placement' | 'parent' | 'deleted'>,
  ownerSupports: boolean,
): boolean {
  return ownerSupports && thread.placement === 'retired' && !thread.parent && !thread.deleted;
}

/** The "Delete…" menu item, shown only where `deletable` allows it. */
export function DeleteMenuItem({
  thread,
  request,
}: {
  thread: Pick<Thread, 'id' | 'host' | 'placement' | 'parent' | 'deleted'>;
  request(id: string): void;
}) {
  const supported = useOwnerSupports(thread.host, 'delete_thread');
  if (!deletable(thread, supported)) return null;
  return (
    <button
      role="menuitem"
      className="danger"
      onClick={() => {
        request(thread.id);
      }}
    >
      Delete…
    </button>
  );
}

export function DeleteDialog({
  thread,
  remove,
  close,
}: {
  thread: Pick<Thread, 'id' | 'title' | 'cwd' | 'lastUsedAt'>;
  /** Deletes thread `id`; `signal`, the dialog's, owns any wait for its host. */
  remove(id: string, signal: AbortSignal): Promise<unknown>;
  close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  /** Sent and under way: the dialog waits for it. Before, while `waiting`, it can still be dismissed. */
  const [deleting, setDeleting] = useState(false);
  const { waiting, run } = useAfterConfirmed();
  const [error, setError] = useState('');
  useEscape(!deleting, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  return (
    <dialog
      className="modal delete-dialog"
      ref={dialog}
      aria-labelledby="delete-title"
      aria-describedby="delete-description"
      onCancel={(event) => {
        event.preventDefault();
        if (!deleting) close();
      }}
    >
      <h2 id="delete-title">Delete thread</h2>
      <p className="delete-thread-title">{thread.title}</p>
      <p>
        {thread.id.slice(0, 8)} · {thread.cwd}
        {thread.lastUsedAt && <> · last used {new Date(thread.lastUsedAt).toLocaleString()}</>}
      </p>
      <p id="delete-description">
        Permanently deletes this thread's history, plans, milestones, PR links and Needs-you items
        on every host. Its working directory and files are not touched. This cannot be undone.
      </p>
      {error && <p role="alert">{error}</p>}
      <div className="delete-actions">
        <button type="button" autoFocus disabled={deleting} onClick={close}>
          Cancel
        </button>
        <button
          type="button"
          className="danger"
          disabled={deleting || waiting}
          onClick={() => {
            setError('');
            // A thread still being created is deleted once its host has it;
            // `remove` drops one its host will never create.
            run(
              [thread.id],
              async (signal) => {
                setDeleting(true);
                try {
                  await remove(thread.id, signal);
                } finally {
                  setDeleting(false);
                }
              },
              true,
            ).then(
              (ran) => {
                if (ran) close();
              },
              (failure: unknown) =>
                setError(failure instanceof Error ? failure.message : String(failure)),
            );
          }}
        >
          {deleting ? 'Deleting…' : waiting ? 'Waiting for the new thread…' : 'Delete'}
        </button>
      </div>
    </dialog>
  );
}
