import { useEffect, useRef, useState } from 'react';
import { act } from './api';
import { useAfterConfirmed } from './afterConfirmed';
import { actionFailure, threadsNamed } from './provisional';
import { useEscape } from './hooks';
import type { Action, Thread, Warp } from './types';

export const WARP_COLORS = [
  'Blue',
  'Green',
  'Amber',
  'Lilac',
  'Coral',
  'Teal',
  'Rose',
  'Olive',
  'Purple',
  'Violet',
  'Magenta',
  'Pink',
  'Red',
  'Crimson',
] as const;

export type WarpDialogTarget = { thread: Thread } | { warp: Warp };

export function WarpDialog({
  target,
  warps,
  close,
}: {
  target: WarpDialogTarget;
  warps: Warp[];
  close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const editing = 'warp' in target ? target.warp : undefined;
  const [name, setName] = useState(editing?.name ?? '');
  const [color, setColor] = useState(
    () =>
      editing?.color ??
      [...WARP_COLORS.keys()].find((color) => !warps.some((warp) => warp.color === color)) ??
      0,
  );
  /** Sent and under way: the dialog waits for it. Before, while `waiting`, it can still be dismissed. */
  const [saving, setSaving] = useState(false);
  const { waiting, run } = useAfterConfirmed();
  const [error, setError] = useState('');
  useEscape(!saving, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  return (
    <dialog
      className="modal warp-dialog"
      ref={dialog}
      aria-labelledby="warp-dialog-title"
      aria-busy={saving || waiting}
      onCancel={(event) => {
        event.preventDefault();
        if (!saving) close();
      }}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (saving || waiting || !name.trim()) return;
          setError('');
          const action: Action =
            'warp' in target
              ? { action: 'update_warp', warp: target.warp.id, name: name.trim(), color }
              : { action: 'create_warp', name: name.trim(), color, threads: [target.thread.id] };
          // A thread still being created joins its warp once its host has it.
          void run(threadsNamed('act', { action }), async () => {
            setSaving(true);
            try {
              await act(action);
            } finally {
              setSaving(false);
            }
          })
            .then((ran) => {
              if (ran) close();
            })
            .catch((error) => setError(actionFailure(error)));
        }}
      >
        <h2 id="warp-dialog-title">{editing ? 'Edit warp' : 'Create warp'}</h2>
        <fieldset disabled={saving || waiting}>
          <label>
            Warp name
            <input
              autoFocus
              required
              value={name}
              onChange={(event) => setName(event.target.value)}
            />
          </label>
          <fieldset className="warp-colors">
            <legend>Color</legend>
            {WARP_COLORS.map((label, index) => (
              <label key={label} title={label}>
                <input
                  type="radio"
                  name="warp-color"
                  value={index}
                  aria-label={label}
                  checked={color === index}
                  onChange={() => setColor(index)}
                  style={{ backgroundColor: `var(--warp-${index})` }}
                />
              </label>
            ))}
          </fieldset>
        </fieldset>
        {error && <p role="alert">{error}</p>}
        <div className="warp-dialog-actions">
          <button type="button" disabled={saving} onClick={close}>
            Cancel
          </button>
          <button className="primary" type="submit" disabled={saving || waiting || !name.trim()}>
            {saving
              ? 'Saving…'
              : waiting
                ? 'Waiting for the new thread…'
                : editing
                  ? 'Save'
                  : 'Create warp'}
          </button>
        </div>
      </form>
    </dialog>
  );
}
