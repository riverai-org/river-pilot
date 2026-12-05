import { listen } from '@tauri-apps/api/event';
import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { act } from './api';
import { DaemonCapabilities } from './hooks';
import { fetchWhenSubscribed } from './subscribed';
import type {
  Item,
  MemoryJournal,
  MemoryJournalEntry,
  MemoryUsage,
  MemoryKind,
  MemoryList,
  MemoryNote,
  MemoryOp,
  MemoryParticipation,
  MemoryPreview,
  Thread,
} from './types';

export const MEMORY_KINDS: MemoryKind[] = [
  'rule',
  'fact',
  'procedure',
  'preference',
  'correction',
  'reference',
];

/** The scope choices a thread offers: everywhere, its repository, its warp. */
export function scopeChoices(context: { repo: string | null; warp: string | null }) {
  const choices: Array<{ value: string; label: string }> = [
    { value: 'global', label: 'Everywhere' },
  ];
  if (context.repo)
    choices.push({ value: `repo:${context.repo}`, label: `This repository (${context.repo})` });
  if (context.warp) choices.push({ value: `warp:${context.warp}`, label: 'This warp' });
  return choices;
}

export function scopeLabel(scope: string) {
  if (scope === 'global') return 'everywhere';
  return scope;
}

/**
 * The Memory view: what River Pilot remembers, by scope, class and status; each
 * note opened, edited, invalidated or purged; what a chosen thread sees on
 * its next model call, exactly. Reads follow `river-pilot-memory` events, so a
 * change made anywhere shows here.
 */
export function Memory({
  threads,
  thread,
  enabled,
  consumeByDefault = true,
  setEnabled,
  select,
  fail,
}: {
  threads: Thread[];
  /** The selected thread, whose layer the preview shows by default. */
  thread?: Thread;
  enabled: boolean;
  /** `memory.toml`'s default for whether threads see memories. */
  consumeByDefault?: boolean;
  setEnabled(enabled: boolean): void;
  select(id: string): void;
  fail(error: unknown): void;
}) {
  const [list, setList] = useState<MemoryList>();
  const [error, setError] = useState('');
  const [status, setStatus] = useState<'all' | 'active' | 'pending' | 'retired'>('active');
  /** How the memories are arranged: by scope, as the memory tree, or as the journal over time. */
  const [view, setView] = useState<'scope' | 'tree' | 'timeline'>('scope');
  // A daemon from before the memory agent knows no journal, folders, or
  // titles: those views and fields are offered only when it does.
  const capabilities = useContext(DaemonCapabilities);
  const filing = capabilities.includes('memory_agent');
  const usage = capabilities.includes('memory_usage');
  const autonomy = capabilities.includes('memory_autonomy');
  // A daemon without the journal gets no timeline, whatever was chosen
  // while a daemon with one was attached.
  const arranged = filing || view === 'scope' ? view : 'scope';
  const [open, setOpen] = useState<string>();
  const [draft, setDraft] = useState<{
    /** The note the draft is of: it is never saved onto another. */
    note: string;
    text: string;
    scope: string;
    kind: MemoryKind;
    /** The revision the draft was opened from: a change made elsewhere since is not overwritten. */
    revision: number;
    /** The folder in the memory tree; empty for the root. */
    path: string;
    title: string;
  }>();
  const [previewFor, setPreviewFor] = useState<string | undefined>(thread?.id);
  const [preview, setPreview] = useState<MemoryPreview>();
  const [adding, setAdding] = useState(false);
  /** The draft whose approval is out, so a second submit of it is not a second memory. */
  const [approving, setApproving] = useState<object>();
  const [added, setAdded] = useState<{ text: string; scope: string; kind: MemoryKind }>({
    text: '',
    scope: 'global',
    kind: 'rule',
  });
  // The approval's own id, kept while the draft is unchanged: a retry after
  // a lost answer gets the memory already recorded, not a second one.
  const addRequest = useRequestId(added);

  // Requests run concurrently, so the newest request's answer is the one
  // shown: an older list or preview landing after a change's refresh would
  // otherwise bring back what the change removed.
  const listRequest = useRef(0);
  const load = useCallback(() => {
    const request = ++listRequest.current;
    void act<MemoryList>({ action: 'memory', op: { op: 'list' } }).then(
      (data) => {
        if (request !== listRequest.current) return;
        setList(data);
        setError('');
      },
      (error: unknown) => {
        if (request === listRequest.current) setError(`Could not load memory: ${String(error)}`);
      },
    );
  }, []);
  // The selected thread is what a preview is of: an answer for another
  // one, arriving late from an earlier selection or a slow change, is not
  // shown and never drives a change.
  const previewTarget = useRef<string>(undefined);
  // A thread its host has not confirmed is previewed once it is.
  const previewWaits = !!threads.find((candidate) => candidate.id === previewFor)?.provisional;
  useEffect(() => {
    previewTarget.current = previewWaits ? undefined : previewFor;
  }, [previewFor, previewWaits]);
  const previewRequest = useRef(0);
  const loadPreview = useCallback(() => {
    const id = previewTarget.current;
    if (!id) return;
    const request = ++previewRequest.current;
    void act<MemoryPreview>({ action: 'memory', op: { op: 'preview', thread: id } }).then(
      (data) => {
        if (request !== previewRequest.current) return;
        if (previewTarget.current === id && data.thread === id) setPreview(data);
      },
      (error: unknown) => {
        if (request !== previewRequest.current) return;
        if (previewTarget.current === id) setError(`Could not preview memory: ${String(error)}`);
      },
    );
  }, []);

  useEffect(() => {
    let active = true;
    const stop = listen('river-pilot-memory', () => {
      load();
      loadPreview();
    });
    const resync = listen('river-pilot-resync', () => {
      load();
      loadPreview();
    });
    fetchWhenSubscribed(
      [stop, resync],
      () => {
        load();
        loadPreview();
      },
      () => active,
    );
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
      void resync.then((unlisten) => unlisten());
    };
  }, [load, loadPreview, previewFor]);

  // What a preview depends on besides the store: the setting and the
  // thread's own context. A change to any of them is a new preview.
  const previewed = threads.find((candidate) => candidate.id === previewFor);
  const previewContext = [
    enabled,
    consumeByDefault,
    previewed?.cwd ?? '',
    previewed?.warp ?? '',
    previewWaits,
  ].join('|');
  useEffect(() => {
    loadPreview();
  }, [loadPreview, previewContext]);

  // A memory saved over the ceiling waits as pending consolidation, which
  // the default list hides: said here until the next change.
  const [heldBack, setHeldBack] = useState<string>();
  /**
   * Runs a change; the saved note when the daemon returned one, `true` for
   * a change without one, and `false` on failure, so a draft is cleared
   * only after its own success.
   */
  const run = (op: MemoryOp) =>
    act<MemoryNote | undefined>({ action: 'memory', op }).then(
      (result): MemoryNote | boolean => {
        setHeldBack(
          result?.status === 'pending' &&
            (op.op === 'approve' || op.op === 'edit' || op.op === 'promote')
            ? result.id
            : undefined,
        );
        load();
        loadPreview();
        return result?.id ? result : true;
      },
      (error: unknown) => {
        fail(error);
        return false;
      },
    );

  const notes = useMemo(() => {
    const all = list?.notes ?? [];
    const shown = all.filter((note) => {
      if (status === 'all') return true;
      if (status === 'active') return note.status === 'verified';
      if (status === 'pending') return note.status === 'pending' || note.status === 'candidate';
      return note.status === 'retired';
    });
    const byScope = new Map<string, MemoryNote[]>();
    for (const note of shown) {
      const group = byScope.get(note.scope) ?? [];
      group.push(note);
      byScope.set(note.scope, group);
    }
    if (arranged === 'tree') {
      const byPath = new Map<string, MemoryNote[]>();
      for (const note of shown) {
        const folder = note.path ?? '';
        const group = byPath.get(folder) ?? [];
        group.push(note);
        byPath.set(folder, group);
      }
      return [...byPath.entries()].sort(([a], [b]) => a.localeCompare(b));
    }
    return [...byScope.entries()].sort(([a], [b]) =>
      a === 'global' ? -1 : b === 'global' ? 1 : a.localeCompare(b),
    );
  }, [list, status, arranged]);

  const opened = list?.notes.find((note) => note.id === open);
  const titleOf = (id: string) => threads.find((candidate) => candidate.id === id)?.title ?? id;

  return (
    <div className="memory">
      {error && <p role="alert">{error}</p>}
      {heldBack && (
        <p role="status" className="memory-held">
          Remembered, but over the memory ceiling: it waits as pending consolidation and reaches no
          model call until room frees. Retire or shorten memories to make room.{' '}
          <button
            type="button"
            className="link"
            onClick={() => {
              setStatus('pending');
              setOpen(heldBack);
              setDraft(undefined);
            }}
          >
            Show it
          </button>
        </p>
      )}
      <div className="memory-head">
        <label className="check">
          <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
          Memory is {enabled ? 'on' : 'off'}
        </label>
        <span className="muted">
          {enabled
            ? 'What you remember here, every thread that consumes memory sees on its next model call.'
            : 'Off: nothing is injected, the store is kept, and turning it on resumes.'}
        </span>
      </div>
      <div className="memory-toolbar">
        <label>
          Show
          <select value={status} onChange={(e) => setStatus(e.target.value as typeof status)}>
            <option value="active">Active</option>
            <option value="pending">Pending and candidates</option>
            <option value="retired">Retired</option>
            <option value="all">All</option>
          </select>
        </label>
        <label>
          View
          <select value={arranged} onChange={(e) => setView(e.target.value as typeof view)}>
            <option value="scope">By scope</option>
            {filing && <option value="tree">Tree</option>}
            {filing && <option value="timeline">Timeline</option>}
          </select>
        </label>
        <button
          type="button"
          onClick={() => {
            setAdding((current) => !current);
          }}
        >
          Remember something
        </button>
      </div>
      {adding && (
        <form
          className="memory-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (!added.text.trim() || approving) return;
            const submitted = added;
            setApproving(submitted);
            void run({
              op: 'approve',
              request: addRequest,
              text: submitted.text.trim(),
              scope: submitted.scope,
              kind: submitted.kind,
            }).then((saved) => {
              setApproving(undefined);
              if (!saved) return;
              // Only the draft that was saved closes the form: text typed
              // since the submission stays in view.
              setAdded((current) => {
                if (current !== submitted) return current;
                setAdding(false);
                return { text: '', scope: 'global', kind: 'rule' };
              });
            });
          }}
        >
          <textarea
            aria-label="What to remember"
            value={added.text}
            placeholder="The exact words every thread should see"
            onChange={(e) => setAdded({ ...added, text: e.target.value })}
            rows={3}
          />
          <ScopeAndKind
            scope={added.scope}
            kind={added.kind}
            context={preview?.context ?? { repo: null, warp: null }}
            onChange={(scope, kind) => setAdded({ ...added, scope, kind })}
          />
          <div className="memory-actions">
            <button type="submit" disabled={!enabled || !added.text.trim() || Boolean(approving)}>
              {approving ? 'Remembering…' : 'Remember'}
            </button>
            <button type="button" onClick={() => setAdding(false)}>
              Cancel
            </button>
          </div>
        </form>
      )}
      <div className="memory-body">
        {arranged === 'timeline' ? (
          <Timeline
            notes={list?.notes ?? []}
            usage={usage}
            revert={autonomy}
            titleOf={titleOf}
            open={(id) => {
              setOpen(id);
              setDraft(undefined);
            }}
            fail={fail}
          />
        ) : (
          <div className="memory-list">
            {notes.length === 0 && <p className="muted">Nothing here yet.</p>}
            {notes.map(([group, members]) => (
              <section key={group}>
                <h4>
                  {arranged === 'tree' ? (group === '' ? 'Unfiled' : group) : scopeLabel(group)}
                </h4>
                <ul>
                  {members.map((note) => (
                    <li key={note.id}>
                      <button
                        type="button"
                        className={`memory-note${open === note.id ? ' open' : ''}`}
                        onClick={() => {
                          setOpen(note.id);
                          setDraft(undefined);
                        }}
                      >
                        <span className={`memory-badge ${note.class}`}>{note.class}</span>
                        <span className={`memory-badge ${note.status}`}>{note.status}</span>
                        <span className="memory-text">
                          {note.title ? <strong>{note.title}: </strong> : null}
                          {note.text.split('\n')[0]}
                        </span>
                      </button>
                    </li>
                  ))}
                </ul>
              </section>
            ))}
          </div>
        )}
        <div className="memory-detail">
          {opened ? (
            <NoteDetail
              note={opened}
              draft={draft}
              setDraft={setDraft}
              context={preview?.context ?? { repo: null, warp: null }}
              titleOf={titleOf}
              select={select}
              open={setOpen}
              all={list?.notes ?? []}
              filing={filing}
              run={run}
            />
          ) : (
            <p className="muted">Open a memory to see where it came from, or to change it.</p>
          )}
          <h4>Preview for a thread</h4>
          <select
            aria-label="Preview for thread"
            value={previewFor ?? ''}
            onChange={(e) => {
              setPreview(undefined);
              setPreviewFor(e.target.value || undefined);
            }}
          >
            <option value="">Choose a thread</option>
            {threads.map((candidate) => (
              <option key={candidate.id} value={candidate.id}>
                {candidate.title}
              </option>
            ))}
          </select>
          {preview && (
            <div className="memory-preview">
              <p className="muted">
                {preview.participation.consume
                  ? `Sees memories for ${preview.context.repo ? `repository ${preview.context.repo}` : 'no repository'}${preview.context.warp ? ' and its warp' : ''}: ${preview.lines} lines, ${preview.bytes} bytes${preview.overTarget ? ' — over the target; consolidate' : ''}.`
                  : 'Does not see memories.'}
              </p>
              <label className="check">
                <input
                  type="checkbox"
                  checked={preview.chosen ? preview.chosen.consume : preview.participation.consume}
                  disabled={!enabled}
                  onChange={(e) =>
                    void run({
                      op: 'choose',
                      thread: preview.thread,
                      participation: {
                        consume: e.target.checked,
                        capture: preview.chosen?.capture ?? preview.participation.capture,
                      } satisfies MemoryParticipation,
                    })
                  }
                />
                This thread sees memories
                {preview.chosen && (
                  <>
                    {' '}
                    <button
                      type="button"
                      className="link"
                      onClick={() => {
                        void run({ op: 'choose', thread: preview.thread, participation: null });
                      }}
                    >
                      (its own choice; use the defaults)
                    </button>
                  </>
                )}
              </label>
              {preview.layer ? (
                <pre className="memory-layer">{preview.layer}</pre>
              ) : (
                <p className="muted">Its next model call gets no memories section.</p>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

function ScopeAndKind({
  scope,
  kind,
  context,
  onChange,
}: {
  scope: string;
  kind: MemoryKind;
  context: { repo: string | null; warp: string | null };
  onChange(scope: string, kind: MemoryKind): void;
}) {
  const choices = scopeChoices(context);
  if (!choices.some((choice) => choice.value === scope))
    choices.push({ value: scope, label: scope });
  return (
    <div className="memory-scope-kind">
      <label>
        Applies
        <select value={scope} onChange={(e) => onChange(e.target.value, kind)}>
          {choices.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.label}
            </option>
          ))}
        </select>
      </label>
      <label>
        Kind
        <select value={kind} onChange={(e) => onChange(scope, e.target.value as MemoryKind)}>
          {MEMORY_KINDS.map((candidate) => (
            <option key={candidate} value={candidate}>
              {candidate}
            </option>
          ))}
        </select>
      </label>
    </div>
  );
}

/**
 * `note` and every memory linked to it by replacement in either
 * direction — what the host purges together.
 */
function purgeFamily(note: MemoryNote, all: readonly MemoryNote[]): MemoryNote[] {
  const family = new Map<string, MemoryNote>([[note.id, note]]);
  for (;;) {
    const before = family.size;
    for (const other of all) {
      if (family.has(other.id)) continue;
      const linked =
        (other.replaces != null && family.has(other.replaces)) ||
        [...family.values()].some((member) => member.replaces === other.id);
      if (linked) family.set(other.id, other);
    }
    if (family.size === before) return [...family.values()];
  }
}

function NoteDetail({
  note,
  draft,
  setDraft,
  context,
  titleOf,
  select,
  open,
  all,
  filing,
  run,
}: {
  note: MemoryNote;
  draft?: {
    note: string;
    text: string;
    scope: string;
    kind: MemoryKind;
    revision: number;
    path: string;
    title: string;
  };
  setDraft(
    draft?:
      | {
          note: string;
          text: string;
          scope: string;
          kind: MemoryKind;
          revision: number;
          path: string;
          title: string;
        }
      | ((current?: {
          note: string;
          text: string;
          scope: string;
          kind: MemoryKind;
          revision: number;
          path: string;
          title: string;
        }) =>
          | {
              note: string;
              text: string;
              scope: string;
              kind: MemoryKind;
              revision: number;
              path: string;
              title: string;
            }
          | undefined),
  ): void;
  context: { repo: string | null; warp: string | null };
  titleOf(id: string): string;
  select(id: string): void;
  /** Opens another memory in this view. */
  open(id: string): void;
  /** Every memory listed, to name what a purge takes with this one. */
  all: readonly MemoryNote[];
  /** The daemon keeps folders and titles (the memory agent's build). */
  filing: boolean;
  run(op: MemoryOp): Promise<MemoryNote | boolean>;
}) {
  const source = note.author.thread;
  /** A thread the note names, the one it came from or the one that filed it. */
  const openThread = (id: string) => {
    select(id);
  };
  const editing = draft?.note === note.id ? draft : undefined;
  /** The draft whose save is out: a second submit of it waits for the first. */
  const [saving, setSaving] = useState<object>();
  /** The candidates whose confirmations are out; a request id holds while one is. */
  const [confirming, setConfirming] = useState<ReadonlySet<string>>(() => new Set());
  const isConfirming = confirming.has(note.id);
  // A daemon from before confirmations would drop the operation unanswered.
  const canConfirm = useContext(DaemonCapabilities).includes('memory_confirm');
  const confirmRequest = useRequestId(`${note.id}:${note.revision}`);
  // The note shown now: a confirmation finishing after the user moved on
  // to another memory does not pull them back.
  const shown = useRef(note.id);
  useEffect(() => {
    shown.current = note.id;
  }, [note.id]);
  return (
    <div className="memory-open">
      <p className="muted">
        {note.class === 'directive' ? 'The user said' : 'A note'} · {note.kind} ·{' '}
        {scopeLabel(note.scope)} · {note.status} · recorded {note.recordedAt.slice(0, 10)}
        {source && (
          <>
            {' '}
            · from{' '}
            <button type="button" className="link" onClick={() => openThread(source)}>
              {titleOf(source)}
            </button>
            {note.author.who === 'agent' &&
              (note.class === 'directive'
                ? ' (the agent’s words, approved by you)'
                : ' (the agent’s words)')}
          </>
        )}
        {note.author.who === 'external' && ' · written by hand outside River Pilot, unverified'}
      </p>
      {(note.title || note.path || note.filing) && (
        <p className="muted memory-filed">
          {note.title && <strong>{note.title}</strong>}
          {note.path && (
            <>
              {note.title ? ' · ' : ''}
              in <code>{note.path}</code>
            </>
          )}
          {note.filing && (
            <>
              {' '}
              · filed by{' '}
              <button type="button" className="link" onClick={() => openThread(note.filing!.by)}>
                {titleOf(note.filing.by)}
              </button>{' '}
              {note.filing.at.slice(0, 10)}
              {note.filing.rationale ? `: ${note.filing.rationale}` : ''}
            </>
          )}
          {(note.related?.length ?? 0) > 0 && (
            <>
              {' '}
              · related:{' '}
              {note.related!.map((other, index) => (
                <span key={other}>
                  {index > 0 ? ', ' : ''}
                  <button
                    type="button"
                    className="link"
                    onClick={() => {
                      open(other);
                    }}
                  >
                    {all.find((candidate) => candidate.id === other)?.title ?? other.slice(0, 8)}
                  </button>
                </span>
              ))}
            </>
          )}
        </p>
      )}
      {editing ? (
        <form
          className="memory-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (saving) return;
            const submitted = editing;
            setSaving(submitted);
            void run({
              op: 'edit',
              id: submitted.note,
              revision: submitted.revision,
              text: submitted.text,
              scope: submitted.scope,
              kind: submitted.kind,
              ...(filing ? { path: submitted.path.trim(), title: submitted.title.trim() } : {}),
            }).then((saved) => {
              setSaving(undefined);
              if (!saved) return;
              setDraft((current) => {
                // Only the draft that was saved closes.
                if (current === submitted) return undefined;
                // Typing on during the save keeps the newer text, now based
                // on the revision the save produced; a draft on another
                // note, or one already rebased, is untouched.
                if (!current || typeof saved !== 'object') return current;
                if (current.note === saved.id && current.revision === submitted.revision) {
                  return { ...current, revision: saved.revision };
                }
                return current;
              });
            });
          }}
        >
          <textarea
            aria-label="Memory text"
            value={editing.text}
            rows={4}
            onChange={(e) => setDraft({ ...editing, text: e.target.value })}
          />
          {filing && (
            <div className="memory-filing">
              <label>
                Title
                <input
                  aria-label="Memory title"
                  value={editing.title}
                  placeholder="A short name"
                  onChange={(e) => setDraft({ ...editing, title: e.target.value })}
                />
              </label>
              <label>
                Folder
                <input
                  aria-label="Memory folder"
                  value={editing.path}
                  placeholder="topic/subtopic"
                  onChange={(e) => setDraft({ ...editing, path: e.target.value })}
                />
              </label>
            </div>
          )}
          <ScopeAndKind
            scope={editing.scope}
            kind={editing.kind}
            context={context}
            onChange={(scope, kind) => setDraft({ ...editing, scope, kind })}
          />
          <div className="memory-actions">
            <button type="submit" disabled={!editing.text.trim() || Boolean(saving)}>
              {saving ? 'Saving…' : 'Save'}
            </button>
            <button type="button" onClick={() => setDraft(undefined)}>
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <>
          <pre className="memory-layer">{note.text}</pre>
          <div className="memory-actions">
            {note.status === 'candidate' &&
              note.class === 'note' &&
              note.author.who !== 'external' &&
              canConfirm && (
                <button
                  type="button"
                  className="primary"
                  title="Make this a directive the threads in its scope see"
                  disabled={isConfirming}
                  onClick={() => {
                    if (isConfirming) return;
                    const id = note.id;
                    setConfirming((current) => new Set(current).add(id));
                    void run({
                      op: 'promote',
                      id,
                      revision: note.revision,
                      request: confirmRequest,
                    }).then((saved) => {
                      setConfirming((current) => {
                        const next = new Set(current);
                        next.delete(id);
                        return next;
                      });
                      if (saved && typeof saved === 'object' && shown.current === id)
                        open(saved.id);
                    });
                  }}
                >
                  {isConfirming ? 'Confirming…' : 'Confirm'}
                </button>
              )}
            {note.status !== 'retired' && (
              <button
                type="button"
                disabled={isConfirming}
                onClick={() => {
                  setDraft({
                    note: note.id,
                    text: note.text,
                    scope: note.scope,
                    kind: note.kind,
                    revision: note.revision,
                    path: note.path ?? '',
                    title: note.title ?? '',
                  });
                }}
              >
                Edit
              </button>
            )}
            {note.status !== 'retired' && (
              <button
                type="button"
                disabled={isConfirming}
                onClick={() => {
                  void run({ op: 'invalidate', id: note.id, revision: note.revision });
                }}
              >
                Retire
              </button>
            )}
            <button
              type="button"
              className="danger"
              onClick={() => {
                const linked = purgeFamily(note, all).filter((other) => other.id !== note.id);
                const also =
                  linked.length === 0
                    ? ''
                    : ` It takes with it the ${linked.length === 1 ? 'memory' : `${linked.length} memories`} linked to it by replacement — ${linked
                        .map(
                          (other) =>
                            `${other.class} “${other.text.slice(0, 40)}${other.text.length > 40 ? '…' : ''}”`,
                        )
                        .join(
                          '; ',
                        )} — their histories are linked by replacement and may hold those words.`;
                if (
                  window.confirm(
                    `Purge this memory? Its text leaves every memory record; copies already in transcripts stay.${also}`,
                  )
                )
                  void run({ op: 'purge', id: note.id, also: linked.map((other) => other.id) });
              }}
            >
              Purge
            </button>
          </div>
        </>
      )}
    </div>
  );
}

/**
 * A UUID that stays while `draft` is the same object and changes with it:
 * the id of the approval a draft is submitted under, so a retry of the
 * same draft repeats the id and a changed draft gets its own.
 */
export function useRequestId(draft: unknown): string {
  const [last, setLast] = useState(() => ({ draft, id: crypto.randomUUID() }));
  if (last.draft !== draft) {
    const next = { draft, id: crypto.randomUUID() };
    setLast(next);
    return next.id;
  }
  return last.id;
}

/**
 * Whether a message can be remembered from: your own words, or the agent's
 * reply — the same reading of a message the host makes before it records a
 * memory. A prompt the scheduler wrote, a recovery prompt, an answer, or a
 * message from another thread is nobody's words to remember.
 */
export function rememberable(item: Item): boolean {
  if (item.kind === 'assistant') return true;
  if (item.kind !== 'user' || item.from) return false;
  if (item.message) return item.message.type === 'text' && !item.message.page;
  return !item.scheduled && !item.interruptedAt && !item.answerTo;
}

/**
 * The journal, newest first: who changed what and when, each change with
 * what it changed — the memory store evolving over time.
 */
function Timeline({
  notes,
  usage: usageKnown,
  revert: revertKnown,
  titleOf,
  open,
  fail,
}: {
  notes: readonly MemoryNote[];
  /** Whether the daemon answers `usage`; an older one would not reply. */
  usage: boolean;
  /** Whether the daemon takes back the memory agent's changes (`revert`). */
  revert: boolean;
  titleOf(id: string): string;
  open(id: string): void;
  fail(error: unknown): void;
}) {
  const [journal, setJournal] = useState<MemoryJournal>();
  const [usage, setUsage] = useState<MemoryUsage>();
  const [loading, setLoading] = useState(false);
  // Changes being taken back: one request each, however often pressed.
  const [reverting, setReverting] = useState<ReadonlySet<string>>(new Set());
  const takeBack = (entry: string) => {
    if (reverting.has(entry)) return;
    setReverting((current) => new Set(current).add(entry));
    void act({ action: 'memory', op: { op: 'revert', entry } })
      .catch(fail)
      .finally(() =>
        setReverting((current) => {
          const next = new Set(current);
          next.delete(entry);
          return next;
        }),
      );
  };
  const request = useRef(0);
  const load = useCallback(
    (before?: string) => {
      const mine = ++request.current;
      setLoading(true);
      if (!before && !usageKnown) setUsage(undefined);
      if (!before && usageKnown) {
        void act<MemoryUsage>({ action: 'memory', op: { op: 'usage' } })
          .then((current) => {
            if (mine === request.current) setUsage(current);
          })
          .catch(fail);
      }
      void act<MemoryJournal>({ action: 'memory', op: { op: 'journal', limit: 100, before } })
        .then((page) => {
          if (mine !== request.current) return;
          setJournal((current) =>
            before && current ? { ...page, entries: [...current.entries, ...page.entries] } : page,
          );
        })
        .catch(fail)
        .finally(() => {
          if (mine === request.current) setLoading(false);
        });
    },
    [fail, usageKnown],
  );
  useEffect(() => {
    let active = true;
    const stop = listen('river-pilot-memory', () => load());
    const resync = listen('river-pilot-resync', () => load());
    fetchWhenSubscribed(
      [stop, resync],
      () => load(),
      () => active,
    );
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
      void resync.then((unlisten) => unlisten());
    };
  }, [load]);
  if (!journal) return <p className="muted">Loading the timeline…</p>;
  // What the store holds now and how it is used: the shape of the layer,
  // and whether memories reach model calls at all.
  const active = notes.filter((note) => note.status === 'verified');
  const directives = active.filter((note) => note.class === 'directive').length;
  const candidates = notes.filter(
    (note) => note.status === 'candidate' || note.status === 'pending',
  ).length;
  const uses = usage?.notes ?? {};
  const seen = Object.values(uses).reduce((sum, use) => sum + use.exposures + use.recalls, 0);
  const unseen = active.filter((note) => {
    const use = uses[note.id];
    return !use || use.exposures + use.recalls === 0;
  }).length;
  if (journal.entries.length === 0) return <p className="muted">Nothing has happened yet.</p>;
  const nameOf = (id: string) => {
    const note = notes.find((candidate) => candidate.id === id);
    return note?.title ?? note?.text.split('\n')[0] ?? `${id.slice(0, 8)} (purged)`;
  };
  const who = (entry: MemoryJournalEntry) =>
    entry.actor.kind === 'human'
      ? 'you'
      : entry.actor.kind === 'system'
        ? 'River Pilot'
        : entry.actor.kind === 'dreamer'
          ? `the memory agent (${titleOf(entry.actor.thread)})`
          : `an agent (${titleOf(entry.actor.thread)})`;
  // A note recorded in place of a memory: that memory as it stood, from
  // the retirement in the same change, so the two read together.
  const superseded = (entry: MemoryJournalEntry) =>
    entry.op === 'create'
      ? journal.entries.find(
          (other) =>
            other.batch === entry.batch && other.op === 'invalidate' && other.id !== entry.id,
        )?.before
      : undefined;
  const changed = (entry: MemoryJournalEntry): string[] => {
    const { after } = entry;
    // A superseding note is compared with the memory it replaced: what
    // changed is the words, the reach, or the kind — it is a new note, so
    // its place and standing are not changes.
    const replaced = superseded(entry);
    const before = entry.before ?? replaced;
    if (!before || !after) return [];
    const parts: string[] = [];
    if (before.text !== after.text) parts.push('text');
    if (before.scope !== after.scope) parts.push(`scope ${before.scope} → ${after.scope}`);
    if (before.kind !== after.kind) parts.push(`kind ${before.kind} → ${after.kind}`);
    if (replaced && !entry.before) return parts;
    if (before.status !== after.status) parts.push(`${before.status} → ${after.status}`);
    if ((before.path ?? '') !== (after.path ?? ''))
      parts.push(`folder ${before.path || '(root)'} → ${after.path || '(root)'}`);
    if ((before.title ?? '') !== (after.title ?? ''))
      parts.push(
        `title ${before.title ? `“${before.title}”` : '(none)'} → ${after.title ? `“${after.title}”` : '(none)'}`,
      );
    if (JSON.stringify(before.related ?? []) !== JSON.stringify(after.related ?? []))
      parts.push('related');
    if (before.importance !== after.importance)
      parts.push(`importance ${before.importance} → ${after.importance}`);
    return parts;
  };
  return (
    <div className="memory-timeline">
      <p className="muted memory-composition">
        Layer: {directives} {directives === 1 ? 'directive' : 'directives'},{' '}
        {active.length - directives} verified {active.length - directives === 1 ? 'note' : 'notes'};{' '}
        {candidates} awaiting you.
        {usage ? (
          <>
            {' '}
            Used {seen} {seen === 1 ? 'time' : 'times'} in model calls
            {unseen > 0 ? `; ${unseen} never yet` : ''}.
          </>
        ) : null}
        {usage?.lastDream ? (
          <>
            {' '}
            Last dream {usage.lastDream.at.replace('T', ' ').slice(0, 16)}:{' '}
            {usage.lastDream.analyzed?.length
              ? `analyzed ${usage.lastDream.analyzed.length} ${
                  usage.lastDream.analyzed.length === 1 ? 'conversation' : 'conversations'
                }`
              : `read ${usage.lastDream.read.length} ${
                  usage.lastDream.read.length === 1 ? 'thread' : 'threads'
                }`}
            {(usage.lastDream.tokensIn ?? 0) + (usage.lastDream.tokensOut ?? 0) > 0
              ? ` (${(
                  (usage.lastDream.tokensIn ?? 0) + (usage.lastDream.tokensOut ?? 0)
                ).toLocaleString('en-US')} tokens in analyses)`
              : ''}
            , proposed {usage.lastDream.proposed.length}, filed {usage.lastDream.filed.length},
            reworded {usage.lastDream.revised?.length ?? 0}, retired{' '}
            {usage.lastDream.retired.length}; its account is in the Memory thread.
          </>
        ) : usage?.dreamHours ? (
          <>
            {' '}
            No dream yet (dreams in the hour after{' '}
            {usage.dreamHours.map((hour) => `${String(hour).padStart(2, '0')}:00`).join(' and ')}
            ).
          </>
        ) : null}
      </p>
      <ol>
        {journal.entries.map((entry) => (
          <li key={entry.id} data-op={entry.op}>
            <span className="memory-when">{entry.at.replace('T', ' ').slice(0, 16)}</span>{' '}
            <span className={`memory-badge ${entry.op}`}>{entry.op}</span>{' '}
            <button
              type="button"
              className="link"
              onClick={() => {
                open(entry.note);
              }}
            >
              {nameOf(entry.note)}
            </button>{' '}
            <span className="muted">by {who(entry)}</span>
            {entry.purged && <span className="muted"> · text purged</span>}
            {entry.reason && <span className="muted"> · {entry.reason}</span>}
            {changed(entry).length > 0 && (
              <span className="muted"> · {changed(entry).join(', ')}</span>
            )}
            {revertKnown && entry.revertible && (
              <>
                {' '}
                <button
                  type="button"
                  className="link"
                  disabled={reverting.has(entry.id)}
                  onClick={() => {
                    takeBack(entry.id);
                  }}
                >
                  {reverting.has(entry.id) ? 'Taking back…' : 'Take back'}
                </button>
              </>
            )}
            {entry.before && entry.after && entry.before.text !== entry.after.text && (
              <details>
                <summary>before / after</summary>
                <pre className="memory-layer">{entry.before.text}</pre>
                <pre className="memory-layer">{entry.after.text}</pre>
              </details>
            )}
            {superseded(entry) && entry.after && superseded(entry)!.text !== entry.after.text && (
              <details>
                <summary>before / after</summary>
                <pre className="memory-layer">{superseded(entry)!.text}</pre>
                <pre className="memory-layer">{entry.after.text}</pre>
              </details>
            )}
          </li>
        ))}
      </ol>
      {journal.more && (
        <button
          type="button"
          disabled={loading}
          onClick={() => {
            load(journal.entries[journal.entries.length - 1]?.id);
          }}
        >
          {loading ? 'Loading…' : 'Earlier'}
        </button>
      )}
    </div>
  );
}
