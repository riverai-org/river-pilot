import { hasListedEfforts, modelEffort } from './models';
import { hideClosing, hideDismissedAlerts, holdReads, reapplyPending, type Intent } from './state';
import { isIdle, isRunning } from './threadStatus';
import type { Snapshot, Thread, Warp } from './types';

export interface ThreadBranch {
  thread: Thread;
  children: ThreadBranch[];
}

/**
 * The configured default model and effort for new threads. When the model's
 * supported efforts are known on `host`, the effort is clamped to one it
 * supports; otherwise the configured effort is preserved until the catalog loads.
 */
export function defaultThreadModel(
  defaults: { model: string; effort: string; explicit?: boolean },
  host?: string,
): { model: string; effort: string } | undefined {
  // Older snapshots omit the flag. Match config.rs: only the two bare
  // installer defaults are automatic, not a bare ID saved in config.toml.
  const explicit =
    defaults.explicit ??
    (defaults.model.trim() !== '' && !['gpt-5.5', 'claude-opus-5-5'].includes(defaults.model));
  if (host && !explicit) return;
  return {
    model: defaults.model,
    effort: hasListedEfforts(defaults.model, host)
      ? modelEffort(defaults.model, defaults.effort, host)
      : defaults.effort,
  };
}

/** The thread whose project a quick new thread joins when no default workspace is set: the selected thread, else the most recently used one. Retired threads, threads whose workspace setup is preparing or failed, and threads that ran on another host are skipped. */
export function workspaceSource(
  threads: Thread[],
  selected: Thread | undefined,
  provisional: ReadonlySet<string>,
): Thread | undefined {
  const usable = (thread: Thread) =>
    thread.placement !== 'retired' &&
    !thread.remote &&
    !thread.setup &&
    !provisional.has(thread.id);
  if (selected && usable(selected)) return selected;
  let latest: Thread | undefined;
  for (const thread of threads)
    if (usable(thread) && (!latest || (thread.lastUsedAt ?? '') > (latest.lastUsedAt ?? '')))
      latest = thread;
  return latest;
}

/**
 * Where the host puts a thread created now in `warp` (null for none), among
 * `threads`, earlier pending ones included: just after the warp's last
 * active thread, else after every thread. Host positions are whole numbers,
 * so halving the gap after a warp's last thread keeps pending threads in the
 * order they were created.
 */
export function createdPosition(threads: Thread[], warp: string | null): number {
  const members = threads.filter(
    (thread) => warp && thread.warp === warp && thread.placement === 'active',
  );
  if (!members.length) return Math.max(-1, ...threads.map((thread) => thread.position)) + 1;
  const last = Math.max(...members.map((thread) => thread.position));
  return (last + Math.floor(last) + 1) / 2;
}

/**
 * `shown` with each thread of `kept` that `shown` lacks laid back in from
 * `current`, where the host puts a thread created now. A thread `shown`
 * holds leaves `kept`. Threads in `uncertain`, whose create may never have
 * reached their host, are laid after the rest, so they never take the slot
 * the host gives a later create.
 */
export function keepCreated(
  shown: Thread[],
  current: Thread[],
  kept: Set<string>,
  uncertain: { has(id: string): boolean } = new Set(),
): Thread[] {
  const ids = new Set(shown.map((thread) => thread.id));
  for (const id of kept) if (ids.has(id)) kept.delete(id);
  const held = [...kept].sort((a, b) => Number(uncertain.has(a)) - Number(uncertain.has(b)));
  const added: Thread[] = [];
  for (const id of held) {
    const thread = current.find((entry) => entry.id === id);
    if (!thread) continue;
    const position = createdPosition([...shown, ...added], thread.warp ?? null);
    added.push({ ...thread, position });
  }
  if (!added.length) return shown;
  return [...added, ...shown].sort((a, b) => a.position - b.position || a.id.localeCompare(b.id));
}

/**
 * Builds a React `setState` updater that overlays optimistic client state onto
 * `derived`. Every mutable overlay collection is snapshotted at call time
 * alongside `derived` so a confirming peer event settling an intent before
 * React flushes the updater (while its own repaint waits for the next
 * animation frame) cannot tear the snapshot and flash pre-edit values.
 */
export function applyDerivedOverlay(
  derived: Pick<Snapshot, 'threads' | 'items' | 'queued' | 'alerts' | 'inboxPending' | 'activity'>,
  overlays: {
    awaiting: Set<string>;
    uncertain: { keys(): Iterable<string> };
    reading?: ReadonlySet<string>;
    hiddenAlerts: Iterable<string>;
    pending: Iterable<Intent>;
    closing: ReadonlySet<string>;
  },
  extra?: Partial<Pick<Snapshot, 'needsHuman' | 'repoUrls'>>,
): (current: Snapshot) => Snapshot {
  for (const thread of derived.threads) overlays.awaiting.delete(thread.id);
  const awaiting = new Set(overlays.awaiting);
  const uncertain = new Set(overlays.uncertain.keys());
  const reading = overlays.reading?.size ? new Set(overlays.reading) : undefined;
  const hiddenAlerts = new Set(overlays.hiddenAlerts);
  const pending = [...overlays.pending].sort((a, b) => a.at - b.at);
  const closing = new Set(overlays.closing);
  return (current) => {
    const threads = keepCreated(derived.threads, current.threads, new Set(awaiting), uncertain);
    const merged: Snapshot = { ...current, ...derived, ...extra, threads };
    const seen = hideDismissedAlerts(reading ? holdReads(merged, reading) : merged, hiddenAlerts);
    return hideClosing(pending.length ? reapplyPending(seen, pending) : seen, closing);
  };
}

export function warpActivity(threads: Thread[]) {
  const activity = new Map<string, { running: number; idle: number; waiting: number }>();
  for (const thread of threads) {
    if (!thread.warp || thread.delegation === 'finished' || thread.placement === 'retired')
      continue;
    const running = isRunning(thread.status);
    const idle = isIdle(thread.status);
    if (!running && !idle && thread.status !== 'waiting') continue;
    let counts = activity.get(thread.warp);
    if (!counts) {
      counts = { running: 0, idle: 0, waiting: 0 };
      activity.set(thread.warp, counts);
    }
    if (running) counts.running++;
    else if (idle) counts.idle++;
    else counts.waiting++;
  }
  return activity;
}

export function threadTree(threads: Thread[]): ThreadBranch[] {
  const nodes = new Map(
    threads.map((thread) => [thread.id, { thread, children: [] as ThreadBranch[] }]),
  );
  const roots: ThreadBranch[] = [];
  for (const node of nodes.values()) {
    const parent = node.thread.parent && nodes.get(node.thread.parent);
    const seen = new Set([node.thread.id]);
    let ancestor = parent;
    while (ancestor && !seen.has(ancestor.thread.id)) {
      seen.add(ancestor.thread.id);
      ancestor = ancestor.thread.parent && nodes.get(ancestor.thread.parent);
    }
    const author = reviewerAuthor(node, nodes);
    if (
      parent &&
      !ancestor &&
      parent.thread.warp === node.thread.warp &&
      (parent.thread.placement === node.thread.placement || node.thread.delegation === 'finished')
    ) {
      parent.children.push(node);
    } else if (author) {
      author.children.push(node);
    } else {
      roots.push(node);
    }
  }
  return roots;
}

/**
 * The thread a live reviewer nests under: its author, while both share a
 * warp and a non-retired placement. A retired reviewer is its own row.
 */
function reviewerAuthor(node: ThreadBranch, nodes: Map<string, ThreadBranch>) {
  const role = node.thread.role;
  if (role?.kind !== 'reviewer' || node.thread.parent) return undefined;
  const author = nodes.get(role.author);
  if (
    !author ||
    author.thread.warp !== node.thread.warp ||
    author.thread.placement !== node.thread.placement ||
    node.thread.placement === 'retired'
  )
    return undefined;
  const seen = new Set([node.thread.id]);
  for (
    let link: ThreadBranch | undefined = author;
    link;
    link = nodes.get(nestsUnder(link.thread) ?? '')
  ) {
    if (seen.has(link.thread.id)) return undefined;
    seen.add(link.thread.id);
  }
  return author;
}

function nestsUnder(thread: Thread): string | null | undefined {
  return thread.role?.kind === 'reviewer' ? thread.role.author : thread.parent;
}

export function threadSegments(
  roots: ThreadBranch[],
  warps: Warp[],
  placement: Thread['placement'],
) {
  const segments: { warp?: Warp; branches: ThreadBranch[] }[] = [];
  for (const branch of roots.filter((branch) => branch.thread.placement === placement)) {
    const warp = warps.find((warp) => warp.id === branch.thread.warp);
    const block =
      placement === 'active' && warp
        ? segments.find((segment) => segment.warp?.id === warp.id)
        : undefined;
    if (block) block.branches.push(branch);
    else segments.push({ warp, branches: [branch] });
  }
  if (placement === 'retired') {
    const recency = new Map(roots.map((branch) => [branch.thread.id, familyLastUsed(branch)]));
    const recentFirst = (a: ThreadBranch, b: ThreadBranch) =>
      recency.get(b.thread.id)!.localeCompare(recency.get(a.thread.id)!);
    segments.sort((a, b) => recentFirst(a.branches[0], b.branches[0]));
  }
  return segments;
}

export function retiredThreadGroups(roots: ThreadBranch[], warps: Warp[], now = new Date()) {
  const cutoff = new Date(now);
  cutoff.setDate(cutoff.getDate() - 7);
  const month = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' });
  const groups: { key: string; label: string; segments: ReturnType<typeof threadSegments> }[] = [];
  for (const segment of threadSegments(roots, warps, 'retired')) {
    const date = new Date(familyLastUsed(segment.branches[0]));
    const recent = date >= cutoff;
    const known = Number.isFinite(date.getTime());
    const key = recent ? 'recent' : known ? `${date.getFullYear()}-${date.getMonth()}` : 'unknown';
    let group = groups.find((group) => group.key === key);
    if (!group) {
      group = {
        key,
        label: recent ? 'Last 7 days' : known ? month.format(date) : 'Unknown date',
        segments: [],
      };
      groups.push(group);
    }
    group.segments.push(segment);
  }
  return groups;
}

function familyLastUsed(branch: ThreadBranch): string {
  return branch.children.reduce((latest, child) => {
    const used = familyLastUsed(child);
    return used > latest ? used : latest;
  }, branch.thread.lastUsedAt ?? '');
}

export function branchContains(branch: ThreadBranch, id: string): boolean {
  return branch.thread.id === id || branch.children.some((child) => branchContains(child, id));
}

/** The children a family draws: a finished delegation only while it holds `selected`. */
export function shownChildren(branch: ThreadBranch, selected: string): ThreadBranch[] {
  return branch.children.filter(
    (child) => child.thread.delegation !== 'finished' || branchContains(child, selected),
  );
}

export function delegatedCounts(branch: ThreadBranch): {
  working: number;
  ready: number;
  blocked: number;
} {
  let working = 0;
  let ready = 0;
  let blocked = 0;
  for (const child of branch.children) {
    if (child.thread.delegation !== 'finished' && child.thread.placement !== 'retired') {
      // A top-level reviewer has nothing to accept; a child reviewer's result is
      // counted as any child's.
      if (child.thread.role?.kind === 'reviewer' && !child.thread.parent) {
        if (isRunning(child.thread.status) || child.thread.status === 'delegating') working++;
        else if (child.thread.status !== 'idle') blocked++;
      } else if (!child.thread.published) {
        // Team conversations are records, not delegated work awaiting review.
        // An idle result_ready child whose parent acknowledged its result is a
        // standing child: its mission continues, nothing awaits review.
        if (
          isRunning(child.thread.status) ||
          child.thread.status === 'delegating' ||
          (child.thread.status === 'idle' &&
            (child.thread.delegation === 'working' ||
              (child.thread.delegation === 'result_ready' && Boolean(child.thread.acknowledged))))
        )
          working++;
        else if (child.thread.status !== 'idle') blocked++;
        else ready++;
      }
    }
    const nested = delegatedCounts(child);
    working += nested.working;
    ready += nested.ready;
    blocked += nested.blocked;
  }
  return { working, ready, blocked };
}

/**
 * The threads a drop position counts among, as the host holds them: those
 * `shown`, and those the window hides while their close is on the way
 * (`hideClosing`), which the host still orders until it deletes them.
 */
export function dropThreads(
  shown: readonly Thread[],
  hidden: Iterable<Thread | undefined>,
): Thread[] {
  const ids = new Set(shown.map((thread) => thread.id));
  const extra = [...hidden].filter(
    (thread): thread is Thread => thread !== undefined && !ids.has(thread.id),
  );
  if (!extra.length) return [...shown];
  return [...shown, ...extra].sort((a, b) => a.position - b.position || a.id.localeCompare(b.id));
}

/**
 * The threads of `closing` its host still orders: each whose close has not
 * been answered yet (`closed` lacks it), and each that another host owns,
 * whose replica this host keeps until that host's delete replicates.
 */
export function orderedWhileClosing(
  closing: Iterable<string>,
  closed: ReadonlySet<string>,
  held: ReadonlyMap<string, Thread>,
  local: (thread: Thread) => boolean,
): Thread[] {
  return [...closing]
    .map((id) => held.get(id))
    .filter(
      (thread): thread is Thread =>
        thread !== undefined && !(closed.has(thread.id) && local(thread)),
    );
}

export function familyDropPosition(
  threads: Thread[],
  moving: ThreadBranch,
  roots: ThreadBranch[],
  to: number,
): number {
  const rest = threads.filter(
    (thread) => thread.placement === moving.thread.placement && !branchContains(moving, thread.id),
  );
  const otherRoots = roots.filter((branch) => branch.thread.id !== moving.thread.id);
  const target = otherRoots[to];
  return target ? rest.findIndex((thread) => thread.id === target.thread.id) : rest.length;
}
