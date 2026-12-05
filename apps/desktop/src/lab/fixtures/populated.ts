import type { Batch } from '../../rows';
import type { TranscriptPage } from '../../transcripts';
import type { Thread } from '../../types';

const MINUTE = 60_000;
const ago = (minutes: number) => new Date(Date.now() - minutes * MINUTE).toISOString();
const later = (minutes: number) => new Date(Date.now() + minutes * MINUTE).toISOString();

export type Sample = [
  title: string,
  patch: Partial<Thread>,
  /** Title of the recorded thread whose transcript it shows. */
  source: string,
  alerts?: number,
];
/** A warp the samples sit in: its id, its name, and its colour's place in the palette. */
export type SampleWarp = [id: string, name: string, color: number];

/** A working week's threads, in every lane and most states, over the recorded four. */
const samples: Sample[] = [
  ['Migrate auth to the OAuth device flow', { status: 'running' }, 'Add a third station'],
  [
    'Bump React to 19.2 and fix type errors',
    { status: 'running', unread: true },
    'Fix formatDuration rounding',
  ],
  ['Triage the flaky checkout e2e', { status: 'waiting' }, 'Add a third station'],
  ['Review billing webhook retries', { unread: true }, 'Explain the extrema search', 1],
  ['Split the search service', { id: 'sample-split', status: 'delegating' }, 'Add a third station'],
  [
    'Extract the index builder',
    { status: 'running', parent: 'sample-split', delegation: 'working' },
    'Fix formatDuration rounding',
  ],
  [
    'Port the query parser',
    { parent: 'sample-split', delegation: 'result_ready' },
    'Fix formatDuration rounding',
  ],
  [
    'Nightly dependency audit',
    {
      persistent: { tickSecs: 24 * 3600 },
      sleep: { until: later(7 * 60), reminder: 'tick', pending: false, tick: true },
    },
    'Explain the extrema search',
  ],
  [
    'Draft the release notes',
    { sleep: { until: later(90), reminder: 'Check that the release tag exists', pending: false } },
    'Explain the extrema search',
  ],
  [
    'Profile the slow dashboard load',
    { unread: true, lastUsedAt: ago(12) },
    'Fix formatDuration rounding',
  ],
  ['Rename env vars to the RIVER_PILOT_ prefix', { status: 'failed' }, 'Fix formatDuration rounding'],
  [
    'Dark mode for the settings page',
    { placement: 'backlog', draft: 'Start from the theme tokens', lastUsedAt: ago(2 * 24 * 60) },
    'Explain the extrema search',
  ],
  [
    'Investigate memory growth in the worker',
    { placement: 'backlog', nudge: { task: 'Take a heap snapshot after an hour' } },
    'Explain the extrema search',
  ],
  [
    'Set up the CI build cache',
    { placement: 'retired', lastUsedAt: ago(5 * 24 * 60) },
    'Fix formatDuration rounding',
  ],
  [
    'Write the onboarding guide',
    { placement: 'retired', lastUsedAt: ago(9 * 24 * 60) },
    'Explain the extrema search',
  ],
];

const PROJECTS: SampleWarp[] = [
  ['warp-payments', 'Payments', 0],
  ['warp-search', 'Search', 2],
  ['warp-mobile', 'Mobile app', 4],
  ['warp-infra', 'Infra', 6],
];
export const CHIEF = 'sample-chief';

/** Many threads across four projects, all reporting to a Chief of Staff that runs them. */
const crowd: Sample[] = (() => {
  const verbs = ['Fix', 'Add', 'Refactor', 'Investigate', 'Document', 'Speed up', 'Test', 'Remove'];
  const subjects: Record<string, string[]> = {
    'warp-payments': [
      'refund webhooks',
      'invoice PDF layout',
      'currency rounding',
      'Stripe retries',
      'tax lines on receipts',
      'the payout ledger',
      'dunning emails',
      'card update flow',
    ],
    'warp-search': [
      'query parser',
      'index builder',
      'typo tolerance',
      'facet counts',
      'ranking weights',
      'search analytics',
      'synonym lists',
      'snippet highlighting',
    ],
    'warp-mobile': [
      'onboarding screens',
      'push permission prompt',
      'offline cache',
      'deep links',
      'dark mode colors',
      'crash on rotate',
      'App Store screenshots',
      'login with Apple',
    ],
    'warp-infra': [
      'CI build cache',
      'staging deploys',
      'log retention',
      'database backups',
      'TLS renewals',
      'autoscaling limits',
      'secret rotation',
      'dependency audit',
    ],
  };
  const shapes: Partial<Thread>[] = [
    { status: 'running' },
    {},
    { unread: true },
    { status: 'waiting' },
    {},
    { placement: 'backlog' },
    { status: 'running', unread: true },
    {},
    { nudge: { task: 'Pick this back up after the review' } },
    { placement: 'retired' },
    {},
    { status: 'failed' },
    { placement: 'backlog', draft: 'Start with the failing case' },
    {},
    { placement: 'retired' },
    { sleep: { until: later(120), reminder: 'Check CI', pending: false } },
  ];
  const sources = [
    'Add a third station',
    'Fix formatDuration rounding',
    'Explain the extrema search',
  ];
  const list: Sample[] = [];
  PROJECTS.forEach(([warp], project) =>
    subjects[warp].forEach((subject, index) => {
      const n = project * 8 + index;
      for (const repeat of [0, 1]) {
        const k = n * 2 + repeat;
        list.push([
          `${verbs[(index + repeat * 3 + project) % verbs.length]} ${subject}`,
          { warp, reportsTo: CHIEF, ...shapes[k % shapes.length] },
          sources[k % sources.length],
          k % 13 === 4 ? 1 : undefined,
        ]);
      }
    }),
  );
  return list;
})();

export interface Built<S> {
  rows: Batch;
  snapshot: S;
  selected: string | null;
  transcripts: Record<string, TranscriptPage>;
  /** Each sample's per-thread reads, copied from the thread it shows. */
  threadReads: Record<string, Record<string, unknown>>;
}

/** The thread that acts for the user: the first icon opens it, and it runs the others. */
const chief: Sample = [
  'Chief of Staff',
  {
    id: CHIEF,
    // Above every other thread, the recorded ones included.
    position: -1,
    status: 'delegating',
    persistent: { tickSecs: 1800 },
    delegate: true,
    instructions:
      'Run my projects: keep every worker thread unblocked, review results, and tell me only what needs me.',
  },
  'Explain the extrema search',
];

/** The recorded project with a busy sidebar and a Chief of Staff: the recorded threads stay, the samples join them. */
export function populatedScene<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
  transcripts: Record<string, TranscriptPage>,
  reads: Record<string, Record<string, unknown>>,
  open: string | null,
): Built<S> {
  return build(rows, snapshot, transcripts, reads, open, [chief, ...samples], []);
}

/** About eighty threads in four projects, with a Chief of Staff at the top running them. */
export function crowdedScene<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
  transcripts: Record<string, TranscriptPage>,
  reads: Record<string, Record<string, unknown>>,
): Built<S> {
  return build(rows, snapshot, transcripts, reads, CHIEF, [chief, ...samples, ...crowd], PROJECTS);
}

/** The recording with `list` added to its threads, in `projects`' warps, open on `open`. */
export function build<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
  transcripts: Record<string, TranscriptPage>,
  reads: Record<string, Record<string, unknown>>,
  open: string | null,
  list: Sample[],
  projects: SampleWarp[],
): Built<S> {
  const [entry] = rows.entries;
  const byTitle = new Map(snapshot.threads.map((thread) => [thread.title, thread]));
  const recorded = snapshot.threads.map((thread) =>
    thread.title === 'Welcome to River Pilot' ? { ...thread, placement: 'retired' as const } : thread,
  );
  const idOf = (index: number) => list[index][1].id ?? `sample-${index}`;
  const added = list.map(([title, patch, source], index): Thread => ({
    ...(byTitle.get(source) ?? recorded[0]),
    id: idOf(index),
    title,
    position: recorded.length + index,
    unread: false,
    status: 'idle',
    activeTurn: false,
    lastUsedAt: ago(4 + index * 9),
    ...patch,
    ...(patch.status === 'running' ? { activeTurn: true } : {}),
  }));
  const threads = [...recorded, ...added];
  /** `source`'s value under `from`, with every mention of that thread renamed to `id`. */
  const copied = <T>(values: Record<string, T>) =>
    Object.fromEntries(
      list.flatMap(([, , source], index) => {
        const from = byTitle.get(source)?.id;
        const value = from && values[from];
        if (!value) return [];
        const id = idOf(index);
        return [[id, JSON.parse(JSON.stringify(value).replaceAll(from, id)) as T]];
      }),
    );
  const warpEntries = projects.map(([id, name, color], index) => ({
    ...entry,
    tbl: 'warps',
    seq: rows.through + threads.length + index + 1,
    key: id,
    thread: null,
    row: { id, body: { id, name, color } },
  }));
  return {
    threadReads: copied(reads),
    rows: {
      ...rows,
      through: rows.through + threads.length + warpEntries.length,
      entries: [
        ...threads.map((thread, position) => ({
          ...entry,
          seq: rows.through + position + 1,
          key: thread.id,
          thread: thread.id,
          row: { id: thread.id, body: thread },
        })),
        ...warpEntries,
      ] as Batch['entries'],
    },
    snapshot: {
      ...snapshot,
      threads,
      alerts: Object.fromEntries(
        list.flatMap(([, , , alerts], index) => (alerts ? [[idOf(index), alerts]] : [])),
      ),
    },
    selected: open,
    transcripts: copied(transcripts),
  };
}

const TEAM: SampleWarp[] = [
  ['warp-staff', 'Staff', 5],
  ['warp-forecast', 'Forecast', 1],
  ['warp-stations', 'Stations', 3],
  ['warp-research', 'Research', 6],
  ['warp-river-pilot', 'River Pilot', 2],
  ['warp-hardware', 'Hardware', 0],
];

/**
 * A team's sidebar run by a Chief of Staff that sits in its own Staff warp
 * beside two standing threads and runs one worker of its own, with a captain
 * per project and their subthreads.
 */
const team: Sample[] = (() => {
  const s = 'Explain the extrema search';
  const f = 'Fix formatDuration rounding';
  const a = 'Add a third station';
  const standing = { persistent: { tickSecs: 3600 } };
  const asleep = {
    ...standing,
    sleep: { until: later(40), reminder: 'tick', pending: false, tick: true },
  };
  const idle = (title: string, warp: string, days: number): Sample => [
    title,
    { warp, lastUsedAt: ago(days * 24 * 60) },
    s,
  ];
  return [
    [
      'Chief of Staff',
      { ...chief[1], warp: 'warp-staff', status: 'delegating', position: -1 },
      s,
      1,
    ],
    [
      'Forecast drift hunt: first pass',
      { parent: CHIEF, delegation: 'working', status: 'running', warp: 'warp-staff' },
      a,
    ],
    ['Janitor', { warp: 'warp-staff', ...asleep }, f],
    ['Pipe Cleaner', { warp: 'warp-staff', ...asleep }, f],
    [
      'Forecast captain',
      { id: 'team-forecast', warp: 'warp-forecast', status: 'delegating', ...standing },
      s,
    ],
    [
      'Forecast ensemble merge',
      { warp: 'warp-forecast', parent: 'team-forecast', delegation: 'working', status: 'running' },
      a,
    ],
    [
      'Forecast model pass by level',
      { warp: 'warp-forecast', parent: 'team-forecast', delegation: 'working', status: 'running' },
      a,
    ],
    [
      'Forecast v2 correctness',
      { warp: 'warp-forecast', parent: 'team-forecast', delegation: 'result_ready' },
      f,
    ],
    ['Forecast ledger baseline', { warp: 'warp-forecast', unread: true }, f],
    ['Ensemble kernel rewrite', { warp: 'warp-forecast', status: 'running' }, a],
    ['Forecast drift capture at fault', { warp: 'warp-forecast', status: 'running' }, a],
    ['Forecast drift two-host repro', { warp: 'warp-forecast', status: 'running' }, a],
    ['Forecast drift 2-host stress loop', { warp: 'warp-forecast', status: 'running' }, a],
    ['Forecast drift hunt: second pass', { warp: 'warp-forecast' }, f],
    ['Stations captain', { warp: 'warp-stations', ...asleep }, s],
    ...['Calibrate the barometers', 'Profile the ingest path', 'Pin the firmware version'].map(
      (title, index) => idle(title, 'warp-stations', 3 + index),
    ),
    ['Research captain', { warp: 'warp-research', ...asleep }, s],
    [
      'Seasonal model plan',
      { id: 'team-seasonal', warp: 'warp-research', status: 'delegating' },
      s,
    ],
    [
      'Pilot task set',
      { warp: 'warp-research', parent: 'team-seasonal', delegation: 'working', status: 'running' },
      a,
    ],
    ['Rainfall archive tokenization', { warp: 'warp-research', status: 'running' }, a],
    ['Mining open weather datasets', { warp: 'warp-research', status: 'running' }, a],
    ['Held-out evaluation sets', { warp: 'warp-research', unread: true }, f],
    ['Calibration program plan', { warp: 'warp-research' }, f],
    ['River Pilot captain', { id: 'team-river-pilot', warp: 'warp-river-pilot', status: 'delegating' }, s],
    [
      'River Pilot: freeze fixes',
      { warp: 'warp-river-pilot', parent: 'team-river-pilot', delegation: 'working', status: 'running' },
      a,
    ],
    ['local for river-pilot', { warp: 'warp-river-pilot' }, f],
    ['Cycle-accurate sensor simulator', { warp: 'warp-hardware' }, f],
  ];
})();

/** A team's warps with the Chief of Staff in its Staff warp, running a worker of its own. */
export function staffScene<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
  transcripts: Record<string, TranscriptPage>,
  reads: Record<string, Record<string, unknown>>,
): Built<S> {
  const built = build(rows, snapshot, transcripts, reads, CHIEF, team, TEAM);
  // The recorded project's own threads wait in the backlog, out of the team's way.
  const recorded = new Set(snapshot.threads.map((thread) => thread.id));
  const shelve = (thread: Thread) =>
    recorded.has(thread.id) ? { ...thread, placement: 'backlog' as const } : thread;
  return {
    ...built,
    rows: {
      ...built.rows,
      entries: built.rows.entries.map((entry) =>
        entry.tbl === 'warps' || !entry.row
          ? entry
          : { ...entry, row: { ...entry.row, body: shelve(entry.row.body as Thread) } },
      ) as Batch['entries'],
    },
    snapshot: { ...built.snapshot, threads: built.snapshot.threads.map(shelve) },
  };
}
