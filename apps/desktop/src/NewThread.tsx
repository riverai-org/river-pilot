import { useEffect, useState } from 'react';
import { openFileDialog } from './fileDialog';
import { act, backend, workflow } from './api';
import {
  getExtensionThreadFlags,
  hasExtensionCapability,
  type ExtensionMetadata,
} from './extensions';
import { defaultHost, hostChoices, hostIdOf, hostOffline, hostsSnapshot, useHosts } from './hosts';
import { onBackdropClick, useEscape } from './hooks';
import { ImportSessions } from './ImportSessions';
import { useWindowChoices, windowLabel } from './Palette';
import { defaultThreadModel } from './threadTree';
import {
  checkFirstRoute,
  confirmFirstRoute,
  confirmsModelRoute,
  pinFirstRoute,
} from './composerDrafts';

/**
 * The form's memory is per host: a project typed for one machine is a
 * path on that machine and means nothing on another.
 */
function formKey(host: string): string {
  return host ? `river-pilot-new-thread:${host}` : 'river-pilot-new-thread';
}

function restoreForm(host: string): { title: string; project: string } {
  try {
    return {
      title: '',
      project: '',
      ...JSON.parse(localStorage.getItem(formKey(host)) ?? '{}'),
    };
  } catch {
    return { title: '', project: '' };
  }
}
import type {
  Config,
  ImportCandidate,
  ModelList,
  Project,
  Thread,
  Warp,
  Worktree,
  WorktreeDefaults,
} from './types';

const NEW_WORKTREE = 'new';

/** A project's workspace lookup, tagged with the project root it answers for. */
export type WorkspaceListing = { root: string; worktrees: Worktree[]; gitless: boolean };

/** The checkout a new thread would use, or undefined until `project`'s own lookup lists it. */
export function threadCwd(
  project: Project | undefined,
  listing: WorkspaceListing | undefined,
  workspace: string,
): string | undefined {
  if (!project || listing?.root !== project.root) return undefined;
  if (listing.gitless || workspace === NEW_WORKTREE) return project.root;
  return listing.worktrees.find((w) => w.path === workspace)?.path;
}

export async function runThreadWorkflow<T extends { host: string; model?: string }>(
  id: string,
  kind: 'quick' | 'create' | 'import',
  defaults: Config | undefined,
  input: T,
): Promise<Thread> {
  const operation = kind === 'quick' ? 'create' : kind;
  const { host, model } = input;
  // A saved provider reference outlives removal of the provider on this computer.
  if (host && defaults && model?.includes('/')) {
    const peer = hostsSnapshot().hosts.find((link) => link.name === host);
    // Older local snapshots predate both the explicit flag and pin forwarding.
    const pinned =
      defaults.defaultModelExplicit && peer?.daemon?.capabilities?.includes('pinned_provider');
    if (!pinned) {
      // Older owners can serve custom models that don't appear in their listing.
      const owner = hostIdOf(host);
      const list = await backend<ModelList>('models', { host: owner }).catch(() => undefined);
      const confirmed =
        list &&
        (list.models.some((entry) => entry.id === model) ||
          (await confirmsModelRoute(owner, model)));
      if (confirmed === undefined) {
        throw new Error(
          `Couldn’t check models on ${host}. Check the connection and update River Pilot on both computers.`,
        );
      }
      if (!confirmed) {
        throw new Error(
          `The linked computer couldn’t use the chosen model (${model}). Check the provider or choose another model in Settings.`,
        );
      }
    }
    pinFirstRoute(id, model);
    const request = pinned ? { ...input, pinnedProvider: true } : input;
    const thread = await workflow<Thread>(id, operation, request);
    if (kind === 'quick') return thread;
    confirmFirstRoute(thread);
    if (!pinned && !(await checkFirstRoute(id))) {
      throw new Error(
        `${host} created the thread but couldn’t confirm the provider for ${model}. Open it in the sidebar and check the model before sending.`,
      );
    }
    return thread;
  }
  return workflow<Thread>(id, operation, input);
}

export function NewThread({
  close,
  created,
  importSessions,
  threads,
  warps,
  project: launched,
  defaultWorkspace,
  model,
  effort,
  config,
  loadingSettings,
  initialHost,
  initialWarp,
  extensionMetadata,
}: {
  close(): void;
  created(thread: Thread): void;
  /** Opens Import sessions in this dialog's place; absent, the dialog offers none. */
  importSessions?(): void;
  /** The host preselected; the configured default otherwise. */
  initialHost?: string;
  /** The warp preselected to join when compatible with the chosen host. */
  initialWarp?: string;
  threads: Thread[];
  warps: Warp[];
  project?: Project;
  defaultWorkspace: string;
  model: string;
  effort: string;
  config: Config;
  loadingSettings?: boolean;
  extensionMetadata?: ExtensionMetadata | null;
}) {
  const hosts = useHosts();
  const choices = hostChoices(hosts);
  // A launch project is a path on this machine, so a form opened for one
  // starts here whatever the default host is.
  const [host, setHost] = useState(() => initialHost ?? (launched ? '' : defaultHost(hosts)));
  const remote = host !== '';
  const hostId = remote ? hostIdOf(host, hosts) : undefined;
  const effectiveModel = defaultThreadModel(
    { model, effort, explicit: config.defaultModelExplicit },
    hostId,
  );
  const launchedHere = remote ? undefined : launched;
  const attachedHost = remote ? host : '';
  const [chosenWindow, setChosenWindow] = useState<number | null>(null);
  // The tiers the chosen host offers, read by its providers.
  const tiers = useWindowChoices(config, model, hostId);
  const windows = effectiveModel ? tiers : [];
  // Only a tier past the default is a choice: the default is none.
  const contextWindow =
    chosenWindow !== null && windows.indexOf(chosenWindow) > 0 ? chosenWindow : null;
  // The tiers changed, with the model, the host or its list: a choice they
  // no longer offer is dropped, and does not return with them.
  const [shownWindows, setShownWindows] = useState(windows.join());
  if (shownWindows !== windows.join()) {
    setShownWindows(windows.join());
    setChosenWindow(contextWindow);
  }
  const [id] = useState(() => crypto.randomUUID());
  const [project, setProject] = useState<Project | undefined>(launchedHere);
  const [restored, setRestored] = useState(() => restoreForm(host));
  const [title, setTitle] = useState(restored.title);
  const [projects, setProjects] = useState<Project[]>(launchedHere ? [launchedHere] : []);
  // A project is a path on the chosen host; this machine's default means
  // nothing elsewhere, so another host starts from its own first project.
  const localDefault = remote ? '' : defaultWorkspace;
  const [projectInput, setProjectInput] = useState(
    launchedHere?.root ?? (localDefault || restored.project),
  );
  const [formHost, setFormHost] = useState(host);
  if (formHost !== host) {
    setFormHost(host);
    const remembered = restoreForm(host);
    setRestored(remembered);
    setProjectInput((remote ? '' : defaultWorkspace) || remembered.project);
    setProject(undefined);
    setProjects([]);
  }
  useEffect(() => {
    localStorage.setItem(formKey(host), JSON.stringify({ title, project: projectInput }));
  }, [host, title, projectInput]);
  const [listing, setListing] = useState<WorkspaceListing>();
  const listed = listing?.root === project?.root ? listing : undefined;
  const worktrees = listed?.worktrees ?? [];
  const gitless = listed?.gitless ?? false;
  const [workspace, setWorkspace] = useState(NEW_WORKTREE);
  const fresh = !gitless && workspace === NEW_WORKTREE;
  const [branch, setBranch] = useState('');
  const [destination, setDestination] = useState('');
  const [defaults, setDefaults] = useState<WorktreeDefaults>();
  const [candidates, setCandidates] = useState<ImportCandidate[]>([]);
  const [saving, setSaving] = useState(false);
  const dismiss = () => {
    if (!saving) close();
  };
  useEscape(!saving, dismiss);
  const [error, setError] = useState('');
  useEffect(() => {
    // Every initialization write is conditional on the input still being
    // what the dialog opened with: once the user has typed a path, no
    // late reply (the project list, a resolved default) may replace it.
    // And on the host the dialog shows now: a reply from the host it showed
    // a moment ago is dropped.
    let active = true;
    const opened = (launchedHere?.root ?? (localDefault || restored.project)).trim();
    const offer = (candidate: Project) => {
      if (!active) return;
      setProjectInput((current) => (current.trim() === opened ? candidate.root : current));
      setProject((current) => current ?? candidate);
    };
    void workflow<Project[]>('', 'projects', { host })
      .then((known) => {
        if (!active) return;
        setProjects(known);
        if (launchedHere) return;
        // The first project offered must work on this host: the configured
        // default or the remembered one, resolved there (so `~` and
        // symlinks are the host's), else the host's own first project. A
        // path from another machine is never offered.
        if (!opened) {
          if (known[0]) offer(known[0]);
          return;
        }
        const listed = known.find((candidate) => candidate.root === opened);
        if (listed) {
          offer(listed);
          return;
        }
        void workflow<Project>('', 'project_root', { path: opened, host })
          .then(offer)
          .catch(() => {
            if (known[0]) offer(known[0]);
          });
      })
      .catch((e) => {
        if (active) setError(String(e));
      });
    return () => {
      active = false;
    };
  }, [launchedHere, localDefault, restored.project, host]);
  useEffect(() => {
    const typed = projectInput.trim();
    if (!typed || typed === project?.root) return;
    let active = true;
    const timer = setTimeout(() => {
      void workflow<Project>('', 'project_root', { path: typed, host })
        .then((resolved) => {
          if (!active) return;
          setProject(resolved);
          if (resolved.root !== typed) setProjectInput(resolved.root);
          setError('');
        })
        .catch((e) => {
          if (active) {
            setProject(undefined);
            setError(String(e));
          }
        });
    }, 300);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [projectInput, project, host]);
  useEffect(() => {
    if (!project) return;
    let active = true;
    const root = project.root;
    void workflow<Worktree[]>('', 'worktrees', { project: root, host })
      .then((list) => {
        if (!active) return;
        setListing({ root, worktrees: list, gitless: false });
        setWorkspace((current) =>
          current === NEW_WORKTREE || list.some((w) => w.path === current) ? current : NEW_WORKTREE,
        );
      })
      .catch(() => {
        if (active) setListing({ root, worktrees: [], gitless: true });
      });
    void workflow<ImportCandidate[]>('', 'import_candidates', { cwd: root, host })
      .then((found) => {
        if (active) setCandidates(found);
      })
      .catch((e) => {
        if (active) {
          setCandidates([]);
          setError(String(e));
        }
      });
    return () => {
      active = false;
    };
  }, [project, host]);
  useEffect(() => {
    if (!project || !fresh) return;
    let active = true;
    const timer = setTimeout(() => {
      void workflow<WorktreeDefaults>('', 'worktree_defaults', {
        project: project.root,
        title,
        host,
      })
        .then((next) => {
          if (active) setDefaults(next);
        })
        .catch((e) => {
          if (active) setError(String(e));
        });
    }, 250);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [project, title, fresh, host]);
  const cwd = threadCwd(project, listing, workspace);
  // A shared daemon's warp holds only that host's threads, and its threads
  // join no other warp: only a warp of the chosen host's kind is offered.
  const chosen = choices.find((choice) => choice.value === host)?.link ?? null;
  const chosenShared =
    chosen?.shared === true || chosen?.daemon?.shared === true ? (chosen.id ?? '') : undefined;
  const requestedWarp = initialWarp
    ? warps.find((w) => w.id === initialWarp && (w.sharedHost ?? undefined) === chosenShared)
    : undefined;
  const sharedWarp =
    requestedWarp ??
    (fresh
      ? undefined
      : warps.find(
          (w) =>
            (w.sharedHost ?? undefined) === chosenShared &&
            threads.some((t) => t.cwd === cwd && t.warp === w.id),
        ));
  const [joinWarp, setJoinWarp] = useState<string | null>(() => initialWarp ?? null);
  const joiningWarp = sharedWarp && joinWarp === sharedWarp.id ? sharedWarp : undefined;
  const availableFlags = getExtensionThreadFlags().filter((flag) =>
    hasExtensionCapability(extensionMetadata, flag.requiredCapability),
  );
  const [selectedFlags, setSelectedFlags] = useState<string[]>([]);
  async function create(threadId: string, input: object) {
    setSaving(true);
    setError('');
    try {
      let thread = await runThreadWorkflow(threadId, 'create', config, {
        ...input,
        host,
        ...(joiningWarp ? { warp: joiningWarp.id } : {}),
        ...effectiveModel,
      });
      if (joiningWarp && thread.warp !== joiningWarp.id) {
        const moved = await act<Thread[]>({
          action: 'assign_warp',
          id: thread.id,
          warp: joiningWarp.id,
        });
        thread = moved.find((t) => t.id === thread.id) ?? thread;
      }
      localStorage.removeItem(formKey(host));
      created(thread);
    } catch (e) {
      setError(String(e));
      setSaving(false);
    }
  }
  async function importSession(candidate: ImportCandidate) {
    setSaving(true);
    setError('');
    try {
      localStorage.removeItem(formKey(host));
      created(
        await runThreadWorkflow(id, 'import', config, {
          source: candidate.source,
          path: candidate.path,
          cwd,
          host,
          title: title.trim() || candidate.title,
          ...effectiveModel,
          contextWindow,
          flags: selectedFlags.length ? selectedFlags : undefined,
        }),
      );
    } catch (e) {
      setError(String(e));
      setSaving(false);
    }
  }
  const ready =
    !loadingSettings &&
    Boolean(project) &&
    projectInput.trim() === project?.root &&
    Boolean(cwd) &&
    (!fresh || Boolean(defaults));
  return (
    <div
      className="modal-backdrop"
      data-tauri-drag-region="deep"
      onClick={onBackdropClick(dismiss)}
    >
      <form
        className="modal new-thread-form"
        data-tauri-drag-region="false"
        onSubmit={(e) => {
          e.preventDefault();
          if (!project || !ready || saving) return;
          void create(id, {
            title,
            cwd,
            newWorktree: fresh,
            branch: fresh ? branch : undefined,
            destination: fresh ? destination : undefined,
            contextWindow,
            flags: selectedFlags.length ? selectedFlags : undefined,
          });
        }}
      >
        <div className="row">
          <h2>New thread</h2>
          <button type="button" aria-label="Cancel new thread" disabled={saving} onClick={dismiss}>
            ×
          </button>
        </div>
        <label>
          Thread name
          <input
            required
            autoFocus
            aria-label="Thread name"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="Investigate startup latency"
          />
        </label>
        {choices.length > 1 && (
          <div className="host-segment" role="radiogroup" aria-label="Host">
            {choices.map((choice) => (
              <button
                key={choice.value}
                type="button"
                role="radio"
                aria-checked={host === choice.value}
                className={`host-choice${host === choice.value ? ' selected' : ''}${hostOffline(choice.link) ? ' offline' : ''}`}
                disabled={saving}
                title={
                  hostOffline(choice.link)
                    ? `${choice.label} is offline; the thread is created when it returns`
                    : `Create the thread on ${choice.label}`
                }
                onClick={() => {
                  setHost(choice.value);
                }}
              >
                {choice.label}
                {hostOffline(choice.link) && <span className="muted"> · offline</span>}
              </button>
            ))}
          </div>
        )}
        {windows.length > 1 && (
          <label>
            Context window
            <select
              aria-label="Context window"
              value={contextWindow ?? ''}
              onChange={(e) => setChosenWindow(e.target.value ? Number(e.target.value) : null)}
            >
              <option value="">Model default ({windowLabel(windows[0])})</option>
              {windows.slice(1).map((tokens) => (
                <option key={tokens} value={tokens}>
                  {windowLabel(tokens)}
                </option>
              ))}
            </select>
          </label>
        )}
        <label>
          Project
          <div className="row">
            <input
              aria-label="Project"
              required
              list="known-projects"
              value={projectInput}
              onChange={(e) => setProjectInput(e.target.value)}
              placeholder="/path/to/repository"
            />
            <datalist id="known-projects">
              {projects.map((p) => (
                <option key={p.root} value={p.root}>
                  {p.name}
                </option>
              ))}
            </datalist>
            <button
              type="button"
              disabled={Boolean(attachedHost)}
              title={
                attachedHost
                  ? `Type a path on ${attachedHost}; this picker browses this computer`
                  : undefined
              }
              onClick={() => {
                void openFileDialog({ directory: true, multiple: false })
                  .then((p) => {
                    if (p) setProjectInput(p);
                  })
                  .catch((e) => setError(String(e)));
              }}
            >
              Browse
            </button>
          </div>
        </label>
        {!gitless && (
          <label>
            Workspace
            <select
              aria-label="Workspace"
              value={workspace}
              onChange={(e) => setWorkspace(e.target.value)}
            >
              <option value={NEW_WORKTREE}>New worktree from fresh default branch</option>
              {worktrees.map((w) => (
                <option key={w.path} value={w.path}>
                  {w.path
                    .replace(/[\\/]+$/, '')
                    .split(/[\\/]/)
                    .pop() || w.path}{' '}
                  · {w.branch ?? 'detached'}
                  {w.primary ? ' · primary' : ''}
                  {w.owner ? ` · used by ${w.owner}` : ''}
                </option>
              ))}
            </select>
          </label>
        )}
        {fresh && project && defaults && (
          <details className="worktree-plan">
            <summary>
              <code>{branch || defaults.branch}</code> →{' '}
              <code>{destination || defaults.destination}</code>
            </summary>
            <div className="row">
              <label>
                Branch
                <input
                  aria-label="New branch"
                  value={branch}
                  placeholder={defaults.branch}
                  onChange={(e) => setBranch(e.target.value)}
                />
              </label>
              <label>
                Destination
                <input
                  aria-label="Worktree destination"
                  value={destination}
                  placeholder={defaults.destination}
                  onChange={(e) => setDestination(e.target.value)}
                />
              </label>
            </div>
          </details>
        )}
        {sharedWarp && (
          <label className="join-warp">
            <input
              type="checkbox"
              aria-label="Join warp"
              checked={Boolean(joiningWarp)}
              onChange={(e) => setJoinWarp(e.target.checked ? sharedWarp.id : null)}
            />
            Join warp “{sharedWarp.name}”
          </label>
        )}
        {availableFlags.map((flag) => {
          const checked = selectedFlags.includes(flag.id);
          return (
            <label key={flag.id} className="join-warp">
              <input
                type="checkbox"
                aria-label={flag.newThreadLabel}
                checked={checked}
                disabled={saving}
                onChange={(e) => {
                  setSelectedFlags((current) =>
                    e.target.checked
                      ? current.includes(flag.id)
                        ? current
                        : [...current, flag.id]
                      : current.filter((id) => id !== flag.id),
                  );
                }}
              />
              {flag.newThreadLabel}
            </label>
          );
        })}
        {candidates.length > 0 && (
          <ImportSessions
            key={project?.root}
            candidates={candidates}
            disabled={saving || loadingSettings || !cwd}
            importSession={(candidate) => void importSession(candidate)}
          />
        )}
        {importSessions && (
          <button
            type="button"
            className="link import-sessions-open"
            disabled={saving}
            onClick={() => {
              importSessions();
            }}
          >
            Import from Claude Code or Codex…
          </button>
        )}
        {error && <p role="alert">{error}</p>}
        <button className="primary" disabled={saving || !ready}>
          {saving ? 'Creating…' : 'Create thread'}
        </button>
        <button
          type="button"
          className="subtle"
          disabled={saving || Boolean(attachedHost)}
          title={
            attachedHost
              ? `Restore is a folder on ${attachedHost}; this picker browses this computer`
              : undefined
          }
          onClick={() => {
            void openFileDialog({ multiple: false, directory: true })
              .then(async (path) => {
                if (path) created(await workflow<Thread>('', 'restore', { path, host }));
              })
              .catch((e) => setError(String(e)));
          }}
        >
          Restore from an archive folder…
        </button>
      </form>
    </div>
  );
}
