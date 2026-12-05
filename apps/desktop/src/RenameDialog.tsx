import { useEffect, useRef, useState } from 'react';
import { useEscape } from './hooks';
import type { Thread } from './types';

/**
 * Renames a thread whose row is not on screen, such as one a warp filter, a fold, Needs you or a
 * split's pill hides, so Rename from the menu bar always has a field.
 */
export function RenameDialog({
  thread,
  rename,
  close,
}: {
  thread: Thread;
  rename(title: string): void;
  close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [title, setTitle] = useState(thread.title);
  useEscape(true, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  return (
    <dialog
      className="modal warp-dialog rename-dialog"
      ref={dialog}
      aria-labelledby="rename-dialog-title"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          const next = title.trim();
          if (next && next !== thread.title) rename(next);
          close();
        }}
      >
        <h2 id="rename-dialog-title">Rename thread</h2>
        <fieldset>
          <label>
            Thread name
            <input
              autoFocus
              value={title}
              onFocus={(event) => event.currentTarget.select()}
              onChange={(event) => setTitle(event.target.value)}
            />
          </label>
        </fieldset>
        <div className="warp-dialog-actions">
          <button type="button" onClick={close}>
            Cancel
          </button>
          <button className="primary" type="submit" disabled={!title.trim()}>
            Rename
          </button>
        </div>
      </form>
    </dialog>
  );
}
