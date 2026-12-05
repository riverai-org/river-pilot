import { useEffect, useRef } from 'react';
import { useEscape } from './hooks';
import type { Thread } from './types';

export type KillChoice = { tools: boolean };

export function KillDialog({
  thread,
  choose,
  close,
}: {
  thread: Pick<Thread, 'id' | 'title'>;
  choose(choice: KillChoice): void;
  close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEscape(true, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  return (
    <dialog
      className="modal kill-dialog"
      ref={dialog}
      aria-labelledby="kill-title"
      aria-describedby="kill-description"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
    >
      <h2 id="kill-title">Kill thread</h2>
      <p className="kill-thread-title">{thread.title}</p>
      <p id="kill-description">
        The agent stops immediately and the thread is put on hold. Kill thread and tools also
        terminates every process its tools started, including ones left running in the background.
      </p>
      <div className="kill-actions">
        <button type="button" autoFocus onClick={close}>
          Cancel
        </button>
        <button
          type="button"
          className="danger"
          onClick={() => {
            choose({ tools: false });
          }}
        >
          Kill thread
        </button>
        <button
          type="button"
          className="danger"
          onClick={() => {
            choose({ tools: true });
          }}
        >
          Kill thread and tools
        </button>
      </div>
    </dialog>
  );
}
