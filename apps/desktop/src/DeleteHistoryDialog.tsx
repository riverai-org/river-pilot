import { useEffect, useRef, useState } from 'react';
import { useEscape } from './hooks';

export {
  KEPT_STORAGE,
  HISTORY_STORAGE,
  clearStoredHistory,
  deleteLocalHistory,
} from './localHistory';

/**
 * What linked hosts do when this computer's history is deleted, as the
 * daemon does it (`crate::local_history`): the one part still waiting on the
 * owner's word, kept here alone with its behaviour there.
 */
export const LINKED_HOSTS =
  'Your linked hosts’ own threads are not deleted: this computer’s copies of them come back the next time each host links. Those hosts drop their copies of this computer’s threads the next time they link.';

/**
 * What a full reset does to how other machines see this one: a new identity
 * (a new host id), and every phone paired again.
 */
export const NEW_IDENTITY =
  'This computer gets a new identity: your linked hosts and phones see a new computer, its threads there no longer this one’s, and every phone must pair again.';

/**
 * Settings → Privacy's confirmation for "Delete all local history", or, for
 * `everything`, "Full reset".
 */
export function DeleteHistoryDialog({
  archiveDirectory,
  everything = false,
  remove,
  close,
}: {
  /** The archive folder `config.toml` names; empty for the data directory's own. */
  archiveDirectory: string;
  /** A full reset: everything goes, for a first run. */
  everything?: boolean;
  /** Deletes; rejects, with the dialog left open, if it could not ask. */
  remove(): Promise<unknown>;
  close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [deleting, setDeleting] = useState(false);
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
      aria-labelledby="delete-history-title"
      aria-describedby="delete-history-description"
      onCancel={(event) => {
        event.preventDefault();
        if (!deleting) close();
      }}
    >
      <h2 id="delete-history-title">{everything ? 'Full reset' : 'Delete all local history'}</h2>
      {everything ? (
        <>
          <p id="delete-history-description">
            Deletes, from this computer only, everything River Pilot keeps: every thread and its
            transcript, the search index, captured tool output, attachments, composer drafts, Daily,
            memory and River Pilot’s archive files, and with them your settings, global instructions
            (AGENTS.md), themes, providers, Privacy choices and every phone pairing. River Pilot
            signs out of every provider first, revoking each as signing out does. Then it starts as
            on a new computer.
          </p>
          <p>{NEW_IDENTITY}</p>
        </>
      ) : (
        <>
          <p id="delete-history-description">
            Deletes, from this computer only: every thread and its transcript, the search index,
            captured tool output, attachments, composer drafts, Daily, memory (the notes River Pilot
            learned from your conversations) and River Pilot’s archive files. Settings, providers,
            sign-ins and phone pairings stay.
          </p>
          <p>{LINKED_HOSTS}</p>
        </>
      )}
      <p>
        River Pilot’s archive files in{' '}
        {archiveDirectory ? <code>{archiveDirectory}</code> : 'its data directory'} go too. If that
        folder is synced, as with Dropbox or iCloud, the deletion syncs to every device that has it.
      </p>
      <p>River Pilot restarts to do this, so running threads stop. This cannot be undone.</p>
      {error && <p role="alert">{error}</p>}
      <div className="delete-actions">
        <button type="button" autoFocus disabled={deleting} onClick={close}>
          Cancel
        </button>
        <button
          type="button"
          className="danger"
          disabled={deleting}
          onClick={() => {
            setDeleting(true);
            setError('');
            remove().catch((failure: unknown) => {
              setDeleting(false);
              setError(failure instanceof Error ? failure.message : String(failure));
            });
          }}
        >
          {deleting
            ? everything
              ? 'Resetting…'
              : 'Deleting…'
            : everything
              ? 'Reset everything'
              : 'Delete all local history'}
        </button>
      </div>
    </dialog>
  );
}
