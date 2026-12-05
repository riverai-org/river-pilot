import { useEffect, useRef } from 'react';
import { useEscape } from './hooks';
import type { Thread } from './types';

export function SubagentHistory({
  parent,
  threads,
  close,
  select,
}: {
  parent: Thread;
  threads: Thread[];
  close(): void;
  select(id: string): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEscape(true, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  const children = threads.filter(
    (thread) => thread.parent === parent.id && thread.delegation === 'finished',
  );
  return (
    <dialog
      ref={dialog}
      className="modal subagent-history"
      aria-labelledby="subagent-history-title"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
      onClick={(event) => {
        if (event.target !== event.currentTarget) return;
        const rect = event.currentTarget.getBoundingClientRect();
        if (
          event.clientX < rect.left ||
          event.clientX > rect.right ||
          event.clientY < rect.top ||
          event.clientY > rect.bottom
        )
          close();
      }}
    >
      <header>
        <h2 id="subagent-history-title">Subthread history</h2>
        <button type="button" aria-label="Close subthread history" onClick={close}>
          ×
        </button>
      </header>
      <p>{parent.title}</p>
      {children.length ? (
        <ul>
          {children.map((thread) => (
            <li key={thread.id}>
              <button
                type="button"
                onClick={() => {
                  close();
                  select(thread.id);
                }}
              >
                <span aria-hidden="true">✓</span>
                <span>{thread.title}</span>
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p>No finished subthreads.</p>
      )}
    </dialog>
  );
}
