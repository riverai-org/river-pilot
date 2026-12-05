import { useEffect, useRef, useState } from 'react';
import { act } from './api';
import { useEscape } from './hooks';
import { MEMORY_KINDS, scopeChoices, useRequestId } from './Memory';
import type { MemoryKind, MemoryNote, MemoryPreview } from './types';

/**
 * Confirms a memory from text the user chose in a message: the exact
 * operative words, where they apply, and what kind of memory it is. The
 * recorded action carries the message it came from, so the memory shows
 * its source; whose words they are is read off that message by the host.
 */
export function RememberDialog({
  threadId,
  itemId,
  text,
  close,
}: {
  threadId: string;
  itemId: string;
  text: string;
  close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [draft, setDraft] = useState(text.trim());
  const [scope, setScope] = useState('global');
  const [kind, setKind] = useState<MemoryKind>('rule');
  const [context, setContext] = useState<MemoryPreview['context']>({ repo: null, warp: null });
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  // Saved over the ceiling: it waits as pending consolidation, which the
  // dialog says rather than promising the next call sees it.
  const [pending, setPending] = useState(false);
  // The approval's own id, kept while the draft is unchanged: a retry after
  // a lost answer gets the memory already recorded, not a second one.
  const request = useRequestId(`${draft}\n${scope}\n${kind}`);
  useEscape(!saving, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  useEffect(() => {
    let active = true;
    void act<MemoryPreview>({ action: 'memory', op: { op: 'preview', thread: threadId } }).then(
      (preview) => {
        if (active && preview?.context) setContext(preview.context);
      },
      () => {},
    );
    return () => {
      active = false;
    };
  }, [threadId]);
  const choices = scopeChoices(context);
  return (
    <dialog
      className="modal remember-dialog"
      ref={dialog}
      aria-labelledby="remember-title"
      aria-busy={saving}
      onCancel={(event) => {
        event.preventDefault();
        if (!saving) close();
      }}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (!draft.trim() || saving) return;
          setSaving(true);
          setError('');
          void act<MemoryNote>({
            action: 'memory',
            op: {
              op: 'approve',
              request,
              sourceThread: threadId,
              sourceItem: itemId,
              text: draft.trim(),
              scope,
              kind,
            },
          })
            .then((note) => {
              if (note?.status === 'pending') setPending(true);
              else close();
            })
            .catch((error: unknown) => setError(String(error)))
            .finally(() => setSaving(false));
        }}
      >
        <h2 id="remember-title">Remember this</h2>
        <p>
          Every thread that consumes memory sees these words on its next model call, as a directive
          you approved, with this message as the source and its author kept. Memories never override
          instructions or grant permissions.
        </p>
        <fieldset disabled={saving}>
          <label>
            What to remember
            <textarea
              aria-label="What to remember"
              value={draft}
              rows={4}
              autoFocus
              onChange={(event) => setDraft(event.target.value)}
            />
          </label>
          <label>
            Applies
            <select value={scope} onChange={(event) => setScope(event.target.value)}>
              {choices.map((choice) => (
                <option key={choice.value} value={choice.value}>
                  {choice.label}
                </option>
              ))}
            </select>
          </label>
          <label>
            Kind
            <select value={kind} onChange={(event) => setKind(event.target.value as MemoryKind)}>
              {MEMORY_KINDS.map((candidate) => (
                <option key={candidate} value={candidate}>
                  {candidate}
                </option>
              ))}
            </select>
          </label>
        </fieldset>
        {error && <p role="alert">{error}</p>}
        {pending && (
          <p role="status">
            Remembered, but over the memory ceiling: it waits as pending consolidation and reaches
            no model call until room frees. Retire or shorten memories in the Memory tab.
          </p>
        )}
        <div className="remember-actions">
          {pending ? (
            <button className="primary" type="button" onClick={close}>
              OK
            </button>
          ) : (
            <>
              <button type="button" disabled={saving} onClick={close}>
                Cancel
              </button>
              <button className="primary" type="submit" disabled={saving || !draft.trim()}>
                {saving ? 'Saving…' : 'Remember'}
              </button>
            </>
          )}
        </div>
      </form>
    </dialog>
  );
}
