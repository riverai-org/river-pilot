import { lazy, Suspense, useEffect, useState } from 'react';
import { act, workflow } from './api';
import { autosaveDelay, DocumentViewSwitch, type DocumentMode } from './DocumentView';
import {
  cancelScheduled,
  draftChanged,
  flushSaves,
  saveNow,
  saveSoon,
  savesRunning,
  useDocumentSaves,
} from './liveSave';
import { Markdown } from './Markdown';
import { copyRichSelection } from './richCopy';
import { useSession } from './session';
import type { Thread } from './types';
import { workspacePath } from './workspace';

/**
 * Unsaved text and the saved version it builds on: `previous`, at `revision`
 * where the document has revisions. `sending` is the text of a save in
 * flight. `awaiting` lists the saved texts the thread can still show from
 * before the last save succeeded, until it reports that save.
 */
type Draft = {
  previous: string;
  revision?: number;
  text: string;
  sending?: string;
  awaiting?: string[];
};

/** Saves `text` over the saved version `base` names; resolves to its new revision, if any. */
type Save = (text: string, base: Draft) => Promise<number | undefined>;

/** The draft while it holds anything the thread does not yet show. */
function pending(draft: Draft | null) {
  return draft &&
    (draft.text !== draft.previous || draft.sending !== undefined || draft.awaiting !== undefined)
    ? draft
    : null;
}

function storedDraft(key: string): Draft | null {
  const stored = localStorage.getItem(key);
  return stored ? (JSON.parse(stored) as Draft) : null;
}

function storeDraft(key: string, draft: Draft | null) {
  if (draft) localStorage.setItem(key, JSON.stringify(draft));
  else localStorage.removeItem(key);
}

/**
 * Saves the stored draft once, after the document's earlier saves, and
 * records the result in it: a save that ends after its view closes still
 * leaves the next one the version it replaced. `text`, when given, is saved
 * in place of the draft's: live preview saves the text it saw, not Editor
 * edits made after leaving it. Resolves to whether it saved.
 */
async function saveStored(key: string, save: Save, failed: (error: string) => void, text?: string) {
  const draft = storedDraft(key);
  const sending = text ?? draft?.text;
  if (!draft || sending === undefined || sending === draft.previous) return false;
  storeDraft(key, { ...draft, sending });
  draftChanged(key);
  try {
    const revision = await save(sending, draft);
    const latest = storedDraft(key);
    storeDraft(
      key,
      pending(
        latest && {
          ...latest,
          previous: sending,
          revision,
          sending: undefined,
          awaiting: [...(draft.awaiting ?? []), draft.previous],
        },
      ),
    );
    return true;
  } catch (error) {
    const latest = storedDraft(key);
    // A revert to the version the failed save replaced stays a draft, now
    // building on the rejected text: the thread may not yet show what made
    // the save fail, so the user resolves it.
    storeDraft(
      key,
      pending(
        latest && {
          ...latest,
          sending: undefined,
          ...(latest.text === latest.previous ? { previous: sending } : {}),
        },
      ),
    );
    failed(String(error));
    return false;
  }
}

const PlanEditor = lazy(() => import('./PlanEditor'));

type LoadedFile = { file: string; path: string; text: string | null; error: string | null };

export function ThreadInstructions({
  thread,
  openDocument,
}: {
  thread: Thread;
  openDocument(path: string): void;
}) {
  if (thread.instructionsFile)
    return (
      <InstructionsFile
        thread={thread}
        file={thread.instructionsFile}
        openDocument={openDocument}
      />
    );
  return (
    <ThreadText
      noun="instructions"
      heading="Thread instructions"
      empty="*No standing instructions yet.*"
      thread={thread}
      saved={thread.instructions}
      save={(text, base) =>
        workflow(thread.id, 'set_thread_instructions', {
          previous: base.previous,
          instructions: text,
        }).then(() => undefined)
      }
      openDocument={openDocument}
    />
  );
}

function InstructionsFile({
  thread,
  file,
  openDocument,
}: {
  thread: Thread;
  file: string;
  openDocument(path: string): void;
}) {
  const [loaded, setLoaded] = useState<LoadedFile | null>(null);
  const [error, setError] = useState('');
  const [clearing, setClearing] = useState(false);
  useEffect(() => {
    let current = true;
    workflow<LoadedFile>(thread.id, 'thread_instructions')
      .then((result) => {
        if (!current) return;
        setLoaded(result);
        setError('');
      })
      .catch((error) => current && setError(String(error)));
    return () => {
      current = false;
    };
  }, [thread.id, file, thread.lastUsedAt, thread.instructions]);
  const shown = loaded?.file === file ? loaded : null;
  return (
    <section className="thread-instructions document-body">
      <header className="row">
        <h2>Thread instructions</h2>
        <button
          type="button"
          disabled={clearing}
          onClick={() => {
            setClearing(true);
            setError('');
            void workflow(thread.id, 'set_thread_instructions', {
              previous: thread.instructions,
              previous_file: file,
              file: '',
            })
              .catch((error) => setError(String(error)))
              .finally(() => setClearing(false));
          }}
        >
          Use text instructions
        </button>
      </header>
      <p className="instructions-file">
        Loaded from <code>{shown?.path ?? file}</code> on every model call. Edit the file to change
        them.
      </p>
      {(error || shown?.error) && <p role="alert">{error || shown?.error}</p>}
      {shown?.text != null ? (
        <div className="markdown instruction-preview" onCopy={copyRichSelection}>
          <Markdown
            text={shown.text || '*The file is empty.*'}
            cwd={workspacePath(thread)}
            openDocument={openDocument}
          />
        </div>
      ) : (
        !error && !shown?.error && <p className="muted">Loading…</p>
      )}
    </section>
  );
}

export function Scratchpad({
  thread,
  openDocument,
}: {
  thread: Thread;
  openDocument(path: string): void;
}) {
  return (
    <ThreadText
      noun="scratchpad"
      heading="Scratchpad"
      empty="*Nothing on the scratchpad yet.*"
      thread={thread}
      saved={thread.scratchpad ?? ''}
      revision={thread.scratchpadRevision ?? 0}
      save={(text, base) =>
        act({
          action: 'set_scratchpad',
          id: thread.id,
          text,
          revision: base.revision ?? thread.scratchpadRevision ?? 0,
        }).then((saved) => (saved as Thread).scratchpadRevision)
      }
      openDocument={openDocument}
    />
  );
}

function ThreadText({
  noun,
  heading,
  empty,
  thread,
  saved,
  revision,
  save,
  openDocument,
}: {
  noun: 'instructions' | 'scratchpad';
  heading: string;
  empty: string;
  thread: Thread;
  saved: string;
  /** The saved text's revision, where the document has revisions. */
  revision?: number;
  save: Save;
  openDocument(path: string): void;
}) {
  const key = `river-pilot-${noun}-draft-${thread.id}`;
  const [draft, setDraft] = useState(() => {
    let stored = storedDraft(key);
    // A save in flight when River Pilot last closed: the thread shows whether it
    // landed. When it shows neither that save nor the version before it, the
    // draft stays as a conflict, a revert to the old version included.
    if (stored?.sending !== undefined && !savesRunning(key)) {
      const sent = stored.sending;
      stored =
        saved === sent
          ? { ...stored, previous: sent, revision, sending: undefined }
          : saved === stored.previous || stored.text !== stored.previous
            ? { ...stored, sending: undefined }
            : { ...stored, previous: sent, sending: undefined };
      storeDraft(key, pending(stored));
    }
    // Without revisions, only the thread shows whether it reported a save
    // made while this view was closed: what it shows now is authoritative.
    if (stored?.awaiting && revision === undefined && !savesRunning(key)) {
      stored = { ...stored, awaiting: undefined };
      storeDraft(key, pending(stored));
    }
    // A draft from a release that stored no revision takes the saved text's
    // revision only when it builds on that text; any other stays a conflict.
    if (
      stored &&
      revision !== undefined &&
      stored.revision === undefined &&
      stored.previous === saved
    ) {
      stored = { ...stored, revision };
      storeDraft(key, stored);
    }
    return stored;
  });
  const [mode, setMode] = useState<DocumentMode>('preview');
  const [error, setError] = useState('');
  // Edits are stored at once: every save reads the stored draft.
  const update = (next: Draft | null) => {
    storeDraft(key, pending(next));
    setDraft(next);
  };
  // The thread as this view had it when a save last started or ended.
  const [threadAtSave, setThreadAtSave] = useState<Thread>();
  const saving = useDocumentSaves(key, () => {
    const stored = storedDraft(key);
    setDraft((current) => stored ?? (current && !pending(current) ? current : null));
    setThreadAtSave(thread);
  });
  const forgetAwaiting = () => {
    if (!draft?.awaiting) return;
    const stored = storedDraft(key);
    if (stored?.awaiting) storeDraft(key, pending({ ...stored, awaiting: undefined }));
    setDraft({ ...draft, awaiting: undefined });
  };
  // Without revisions, a thread update that arrives after a save ended is at
  // least as new as that save: the daemon sends the save's own update before
  // its reply and delivers only each thread's newest state. What it shows is
  // authoritative, even a restored earlier text, though the update showing
  // the save itself was never delivered.
  if (threadAtSave && thread !== threadAtSave) {
    setThreadAtSave(undefined);
    if (revision === undefined && !savesRunning(key)) forgetAwaiting();
  }
  // After a reconnect the thread's text is likewise authoritative.
  const session = useSession();
  const [seenSession, setSeenSession] = useState(session);
  if (session !== seenSession) {
    setSeenSession(session);
    if (revision === undefined && !savesRunning(key)) forgetAwaiting();
  }
  // The thread has reported the last save once it shows that save's
  // revision, or, without revisions, text no earlier save left behind.
  if (
    draft?.awaiting &&
    (revision !== undefined && draft.revision !== undefined
      ? revision >= draft.revision
      : saved === draft.previous || !draft.awaiting.includes(saved))
  ) {
    const stored = storedDraft(key);
    if (stored?.awaiting) storeDraft(key, pending({ ...stored, awaiting: undefined }));
    setDraft({ ...draft, awaiting: undefined });
  }
  // A save of the same text by someone else moves only the revision: the
  // draft still builds on what the thread shows, so it takes that revision.
  if (
    draft &&
    revision !== undefined &&
    draft.revision !== undefined &&
    draft.revision < revision &&
    draft.previous === saved &&
    draft.sending === undefined &&
    draft.awaiting === undefined
  ) {
    const stored = storedDraft(key);
    if (stored?.revision === draft.revision) storeDraft(key, pending({ ...stored, revision }));
    setDraft({ ...draft, revision });
  }
  const base: Pick<Draft, 'previous' | 'revision'> =
    draft?.awaiting !== undefined
      ? { previous: draft.previous, revision: draft.revision }
      : { previous: saved, revision };
  const current = base.previous;
  const edited = draft !== null && draft.text !== (draft.sending ?? draft.previous);
  // The draft shows while it holds anything the thread does not, a save in flight included.
  const shown = pending(draft)?.text ?? current;
  // The thread moved off the version the draft builds on. A draft with a
  // save in flight counts too, unless the thread already shows that save.
  const changed =
    draft !== null &&
    draft.previous !== current &&
    saved !== draft.sending &&
    (mode !== 'live' || pending(draft) !== null);
  const label = noun[0].toUpperCase() + noun.slice(1);
  const saveDraft = (text?: string) => () => saveStored(key, save, setError, text);
  // Live preview saves after a pause, and at once when the view changes,
  // after any save in flight; a scheduled save still runs once the view
  // closes. It does not save over a change it already shows as a conflict.
  const editLive = (text: string) => {
    // A pending draft keeps the version it builds on until its save ends or
    // the user resolves a conflict; only a settled draft follows the thread.
    const kept = pending(draft);
    update(kept ? { ...kept, text } : { ...draft, ...base, text });
    setError('');
    if (!changed) saveSoon(key, saveDraft(text), autosaveDelay);
  };
  const edit = (next: DocumentMode) => {
    if (saving && mode === 'editor') return;
    if (mode === 'live' && next !== 'live') flushSaves(key);
    // Entering live preview with unsaved edits saves them after the pause.
    if (next === 'live' && mode !== 'live' && edited && !changed)
      saveSoon(key, saveDraft(draft.text), autosaveDelay);
    // Editor starts from the shown draft; with none pending, from the saved text.
    if (next === 'editor' && !pending(draft)) update({ ...draft, ...base, text: current });
    setMode(next);
  };
  const cancel = () => {
    update(null);
    setMode('preview');
    setError('');
  };
  const conflict = changed && (
    <p role="alert">
      Saved {noun} changed. Your draft is safe.{' '}
      <button
        type="button"
        disabled={saving}
        onClick={() => {
          update(mode === 'live' ? null : { ...base, text: current });
          setError('');
        }}
      >
        Load saved {noun}
      </button>
    </p>
  );
  return (
    <section className={`thread-${noun} document-body`}>
      <header className="row">
        <h2>{heading}</h2>
        <DocumentViewSwitch mode={mode} onChange={edit} />
      </header>
      {mode === 'live' ? (
        <>
          {conflict}
          {error && <p role="alert">{error}</p>}
          <div className="instruction-preview">
            <Suspense fallback={<p role="status">Opening editor…</p>}>
              <PlanEditor
                initialValue={shown}
                label={label}
                live
                placeholder={empty.replace(/^\*|\*$/g, '')}
                cwd={workspacePath(thread)}
                openDocument={openDocument}
                onChange={editLive}
              />
            </Suspense>
          </div>
        </>
      ) : mode === 'editor' && draft ? (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (saving || changed) return;
            setError('');
            // An explicit save writes the latest draft, which covers any scheduled live save.
            cancelScheduled(key);
            saveNow(key, async () => {
              if (await saveDraft()()) setMode('preview');
            });
          }}
        >
          <textarea
            aria-label={label}
            autoFocus
            rows={16}
            value={draft.text}
            disabled={saving}
            onChange={(event) => update({ ...draft, text: event.target.value })}
          />
          {conflict}
          {error && <p role="alert">{error}</p>}
          <div className="row">
            <button type="button" disabled={saving} onClick={cancel}>
              Cancel
            </button>
            <button className="primary" type="submit" disabled={saving || changed}>
              {saving ? 'Saving…' : `Save ${noun}`}
            </button>
          </div>
        </form>
      ) : (
        <div className="markdown instruction-preview" onCopy={copyRichSelection}>
          {edited && <p className="muted">Unsaved draft</p>}
          <Markdown text={shown || empty} cwd={workspacePath(thread)} openDocument={openDocument} />
        </div>
      )}
    </section>
  );
}
