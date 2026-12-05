import type { Milestone, PullRequest, Thread, Warp } from './types';

export interface WorkReport {
  from: string;
  to: string;
  coverage: string;
  threads: Thread[];
  warps: Warp[];
  outcomes: (Milestone & { occurredAt: string; currentState: string })[];
  merges: (PullRequest & { occurredAt: string })[];
  planned: Milestone[];
}

export type WorkRange = 'today' | 'yesterday' | 'seven' | 'week';
export const workRanges: [WorkRange, string][] = [
  ['today', 'Today'],
  ['yesterday', 'Yesterday'],
  ['seven', 'Last 7 days'],
  ['week', 'Last week'],
];

export function localDate(date: Date): string {
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
}

export function workRange(range: WorkRange, now = new Date()) {
  const from = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const to = new Date(from);
  if (range === 'yesterday') {
    from.setDate(from.getDate() - 1);
    to.setDate(to.getDate() - 1);
  } else if (range === 'seven') {
    from.setDate(from.getDate() - 6);
  } else if (range === 'week') {
    const sinceMonday = (from.getDay() + 6) % 7;
    from.setDate(from.getDate() - sinceMonday - 7);
    to.setDate(to.getDate() - sinceMonday - 1);
  }
  return { from: localDate(from), to: localDate(to) };
}

export function workBounds(from: string, through: string) {
  const start = new Date(`${from}T00:00:00`);
  const end = new Date(`${through}T00:00:00`);
  if (localDate(start) !== from || localDate(end) !== through || start > end)
    throw new Error(
      `Choose valid work log dates with start on or before end: ${from} through ${through}`,
    );
  end.setDate(end.getDate() + 1);
  return { from: start.toISOString(), to: end.toISOString() };
}

export type WorkKind = Milestone['kind'] | 'merged PR';

export interface WorkEntry {
  id: string;
  threadId: string;
  title: string;
  kind: WorkKind;
  at: string;
  evidence: string[];
  currentState?: string;
  /** The merged pull request this entry is, or cites as evidence. */
  pr?: { number: number; url: string };
}

/** Completed results and merges in the report, newest first. */
export function workEntries(report: WorkReport, threadId?: string): WorkEntry[] {
  const merged = new Map(
    report.merges.map((pr) => [pr.url, { number: pr.number, url: pr.url }] as const),
  );
  const entries: WorkEntry[] = [
    ...report.outcomes
      .filter((result) => result.state === 'completed')
      .map((result) => ({
        id: result.id,
        threadId: result.threadId,
        title: result.title,
        kind: result.kind,
        at: result.occurredAt,
        evidence: result.evidence,
        currentState: result.currentState,
        pr: result.evidence.map((evidence) => merged.get(evidence)).find((pr) => pr),
      })),
    ...report.merges.map((pr) => ({
      id: pr.id,
      threadId: pr.threadId,
      title: pr.title,
      kind: 'merged PR' as const,
      at: pr.occurredAt,
      evidence: [pr.url],
      pr: merged.get(pr.url),
    })),
  ];
  entries.sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  return threadId ? entries.filter((entry) => entry.threadId === threadId) : entries;
}

export function workGroups(report: WorkReport, threadId?: string) {
  return workThreadGroups(report, workEntries(report, threadId));
}

const kindOrder: WorkKind[] = [
  'feature',
  'bug',
  'investigation',
  'triage',
  'benchmark',
  'cleanup',
  'merged PR',
];

/** The kinds these entries have, in a fixed order. */
export function workKinds(entries: WorkEntry[]): WorkKind[] {
  const present = new Set(entries.map((entry) => entry.kind));
  return kindOrder.filter((kind) => present.has(kind));
}

/** Entries of one kind whose title, evidence or thread title contains the query. */
export function matchingEntries(
  report: WorkReport,
  entries: WorkEntry[],
  filter: { query: string; kind?: WorkKind },
): WorkEntry[] {
  const query = filter.query.trim().toLocaleLowerCase();
  const threads = new Map(report.threads.map((thread) => [thread.id, thread.title]));
  return entries.filter(
    (entry) =>
      (!filter.kind || entry.kind === filter.kind) &&
      (!query ||
        [entry.title, threads.get(entry.threadId) ?? '', ...entry.evidence].some((text) =>
          text.toLocaleLowerCase().includes(query),
        )),
  );
}

export interface WorkDay {
  /** The local calendar day, as `localDate` writes it. */
  date: string;
  relative?: 'today' | 'yesterday';
  entries: WorkEntry[];
}

/** Groups entries by the local day they happened on, keeping their order. */
export function workDays(entries: WorkEntry[], now = new Date()): WorkDay[] {
  const today = localDate(now);
  const yesterday = localDate(new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1));
  const days = new Map<string, WorkDay>();
  for (const entry of entries) {
    const date = localDate(new Date(entry.at));
    let day = days.get(date);
    if (!day) {
      const relative = date === today ? 'today' : date === yesterday ? 'yesterday' : undefined;
      day = { date, relative, entries: [] };
      days.set(date, day);
    }
    day.entries.push(entry);
  }
  return [...days.values()];
}

export interface WorkThreadGroup<T> {
  id: string;
  thread: Thread | undefined;
  entries: T[];
}

function workThreadGroups<T extends { threadId: string }>(
  report: WorkReport,
  entries: T[],
): WorkThreadGroup<T>[] {
  const groups = new Map<string, { thread: Thread | undefined; entries: T[] }>();
  for (const entry of entries) {
    let group = groups.get(entry.threadId);
    if (!group) {
      group = {
        thread: report.threads.find((thread) => thread.id === entry.threadId),
        entries: [],
      };
      groups.set(entry.threadId, group);
    }
    group.entries.push(entry);
  }
  return [...groups.entries()].map(([id, group]) => ({ id, ...group }));
}

export function plannedGroups(report: WorkReport, threadId?: string) {
  return workThreadGroups(
    report,
    threadId ? report.planned.filter((result) => result.threadId === threadId) : report.planned,
  );
}

export function workWarpGroups<T>(report: WorkReport, groups: WorkThreadGroup<T>[]) {
  const warps = new Map(report.warps.map((warp) => [warp.id, warp]));
  const grouped = new Map<string | null, WorkThreadGroup<T>[]>();
  for (const group of groups) {
    const id = group.thread?.warp && warps.has(group.thread.warp) ? group.thread.warp : null;
    const threads = grouped.get(id) ?? [];
    threads.push(group);
    grouped.set(id, threads);
  }
  return [...grouped]
    .map(([id, threads]) => ({
      id,
      title: id === null ? 'Unwarped threads' : warps.get(id)!.name,
      threads,
    }))
    .sort((a, b) => Number(a.id === null) - Number(b.id === null));
}

export function workSummary(report: WorkReport, threadId?: string) {
  const lastDay = new Date(Date.parse(report.to) - 1);
  const lines = [
    'Summarize this work log into a few changelog-sized bullets for a progress update. Group related work, keep current plans separate, and cite evidence. Preserve measured baseline and final values, units, speedups, percentage changes, and relevant workload conditions. Keep estimates distinct from measurements and do not invent missing numbers. Do not infer deployment from a completion or merge.',
    '',
    `# Work log · ${localDate(new Date(report.from))} – ${localDate(lastDay)}`,
    report.coverage,
  ];
  lines.push('', '## Completed');
  for (const warp of workWarpGroups(report, workGroups(report, threadId))) {
    if (!threadId) lines.push('', `### ${warp.title}`);
    for (const group of warp.threads) {
      lines.push('', `${threadId ? '###' : '####'} ${group.thread?.title ?? group.id}`);
      for (const entry of group.entries) {
        const state =
          entry.currentState && entry.currentState !== 'completed'
            ? `; now ${entry.currentState}`
            : '';
        lines.push(
          `- ${entry.title} (${entry.kind}${state}; ${localDate(new Date(entry.at))})`,
          ...entry.evidence.map((evidence) => `  - ${evidence}`),
        );
      }
    }
  }
  const planned = plannedGroups(report, threadId);
  lines.push('', '## Up next · current plans');
  if (!planned.length) lines.push('No planned results recorded.');
  for (const warp of workWarpGroups(report, planned)) {
    if (!threadId) lines.push('', `### ${warp.title}`);
    for (const group of warp.threads) {
      lines.push('', `${threadId ? '###' : '####'} ${group.thread?.title ?? group.id}`);
      lines.push(...group.entries.map((result) => `- ${result.title}`));
    }
  }
  return lines.join('\n');
}
