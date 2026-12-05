import type { PrIndex } from '../../prIndex';
import type { Batch, Entry } from '../../rows';
import type { TranscriptPage } from '../../transcripts';
import type { Item, Milestone, NeedsHuman, PullRequest, StatusActivity, Thread } from '../../types';
import type { WorkReport } from '../../workLog';
import { emptyStatus } from './inbox';
import { build, type Built, type Sample, type SampleWarp } from './populated';

/**
 * A team pretraining a code model, written by hand: three warps of threads,
 * most of them at work, and what its week leaves in History, the Inbox and Pull
 * requests. The setup wizard's pictures (`src/setup/`) are taken from the
 * scenes built on it, so a new user sees a team's real work, not a tide
 * table's. The threads' conversations are still the sample project's. Not
 * recorded from a host.
 */
const WARP = 'warp-pretraining';
const EVALS_WARP = 'warp-evals';
const DATA_WARP = 'warp-data';
const WARPS: SampleWarp[] = [
  [WARP, 'Pretraining', 1],
  [EVALS_WARP, 'Evals', 3],
  [DATA_WARP, 'Data', 2],
];
const LEAD = 'model-captain';

const CAPTAIN = 'Pretraining captain';
const TOKENIZE = 'Tokenize git history';
const MINE = 'Mine Rust crates for training data';
const HELD_OUT = 'Held-out perplexity sets';
const BASELINE = 'Loss baseline at 40k steps';
const CAPTURE = 'Capture the NaN at step 41k';
const REPRO = 'Two-GPU repro of the NaN';
const LOADER = 'Data loader throughput';
const EVALS = 'Long-context eval suite';
const SWEEP = 'Warmup sweep: 2k to 8k steps';
const HUMANEVAL = 'HumanEval regression check';
const BY_LANGUAGE = 'Perplexity by language';
const DEDUP = 'Dedup the crawl';
const LICENSES = 'License filter for crates';

const MINUTE = 60_000;
const ago = (minutes: number) => new Date(Date.now() - minutes * MINUTE).toISOString();
const REPO = 'https://github.com/example/pretrain';

/**
 * Three warps: Pretraining, a captain with two threads under it and three of its own beside
 * them; Evals; and Data.
 */
const team: Sample[] = (() => {
  const explain = 'Explain the extrema search';
  const fix = 'Fix formatDuration rounding';
  const add = 'Add a third station';
  const under = { warp: WARP, parent: LEAD };
  return [
    [
      CAPTAIN,
      { id: LEAD, warp: WARP, status: 'delegating', persistent: { tickSecs: 3600 } },
      explain,
    ],
    [TOKENIZE, { ...under, delegation: 'working', status: 'running' }, add],
    [MINE, { ...under, delegation: 'working', status: 'running' }, add],
    [BASELINE, { warp: WARP, unread: true, lastUsedAt: ago(71) }, fix],
    [CAPTURE, { warp: WARP, status: 'running' }, add],
    [REPRO, { warp: WARP, status: 'running' }, add],
    [EVALS, { warp: EVALS_WARP, status: 'running' }, add],
    [HUMANEVAL, { warp: EVALS_WARP, status: 'running' }, add],
    [BY_LANGUAGE, { warp: EVALS_WARP, unread: true, lastUsedAt: ago(38) }, fix],
    [HELD_OUT, { warp: EVALS_WARP, lastUsedAt: ago(64) }, fix],
    [SWEEP, { warp: EVALS_WARP }, fix],
    [LOADER, { warp: DATA_WARP, status: 'running' }, add],
    [DEDUP, { warp: DATA_WARP, status: 'running' }, add],
    [LICENSES, { warp: DATA_WARP, lastUsedAt: ago(130) }, fix],
  ];
})();

/** The team alone in the window: the sample project's own threads are left out. */
export function modelTeam<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
  transcripts: Record<string, TranscriptPage>,
  reads: Record<string, Record<string, unknown>>,
): Built<S> {
  const built = build(rows, snapshot, transcripts, reads, LEAD, team, WARPS);
  const recorded = new Set(snapshot.threads.map((thread) => thread.id));
  return {
    ...built,
    rows: {
      ...built.rows,
      entries: built.rows.entries.filter((entry) => !recorded.has(entry.key)) as Batch['entries'],
    },
    snapshot: {
      ...built.snapshot,
      threads: built.snapshot.threads.filter((thread) => !recorded.has(thread.id)),
    },
  };
}

const titled = (threads: Thread[], title: string) =>
  threads.find((thread) => thread.title === title)!;

/** The team's week of results, dated back from `now` so it falls inside the default range. */
export function modelHistory(threads: Thread[], now = new Date()): WorkReport {
  const at = (daysAgo: number, hour: number, minute: number) =>
    new Date(
      now.getFullYear(),
      now.getMonth(),
      now.getDate() - daysAgo,
      hour,
      minute,
    ).toISOString();
  const merged = `${REPO}/pull/208`;
  const result = (
    id: string,
    owner: string,
    kind: Milestone['kind'],
    title: string,
    occurredAt: string,
    evidence: string[],
  ) => ({
    id,
    threadId: titled(threads, owner).id,
    title,
    kind,
    state: 'completed' as const,
    currentState: 'completed',
    evidence,
    area: 'training',
    at: occurredAt,
    occurredAt,
    revision: 1,
  });
  return {
    from: at(6, 0, 0),
    to: at(-1, 0, 0),
    coverage:
      'Results threads recorded and merges River Pilot saw. A merge does not confirm a deployment.',
    threads,
    warps: [],
    outcomes: [
      result(
        'nan-cause',
        CAPTURE,
        'investigation',
        'Traced the NaN at step 41k to fp16 overflow in the attention logits',
        at(0, 9, 44),
        ['runs/nan-41k/activations.pt'],
      ),
      result('clip', REPRO, 'bug', 'Clipped gradients before the scaler step', at(0, 9, 40), [
        'tests/test_amp.py',
      ]),
      result(
        'long-context',
        EVALS,
        'feature',
        'Added a long-context suite to the eval harness',
        at(1, 17, 12),
        ['evals/long_context.py'],
      ),
      result(
        'shards',
        LOADER,
        'cleanup',
        'Moved the loader to memory-mapped shards and dropped the JSONL reader',
        at(1, 11, 5),
        [merged],
      ),
      result(
        'tokens',
        TOKENIZE,
        'benchmark',
        'Measured tokenizer v2 at 11% fewer tokens on held-out code',
        at(4, 10, 15),
        ['bench/tokenizer_v2.txt'],
      ),
      result(
        'triage',
        CAPTAIN,
        'triage',
        'Sorted 9 failed runs into three causes',
        at(4, 9, 2),
        [],
      ),
    ],
    merges: [
      {
        id: 'model-pr-208',
        threadId: titled(threads, LOADER).id,
        url: merged,
        title: 'Memory-map the training shards',
        number: 208,
        state: 'MERGED',
        mergedAt: at(1, 14, 31),
        occurredAt: at(1, 14, 31),
      } as PullRequest & { occurredAt: string },
    ],
    planned: [
      {
        id: 'warmup-sweep',
        threadId: titled(threads, SWEEP).id,
        title: 'Sweep warmup from 2k to 8k steps',
        kind: 'feature',
        state: 'planned',
        evidence: [],
        area: 'training',
        at: at(0, 8, 0),
        revision: 1,
      },
    ],
  };
}

/**
 * The team's Inbox, one of each declared kind as `inboxItems` has them: a
 * question and an approval with the open items behind them, a pull request to
 * merge, an action, three decisions and a dismissed one.
 */
export function modelInbox(threads: Thread[], rows: Batch): { rows: Batch; needs: NeedsHuman[] } {
  const of = (title: string) => titled(threads, title);
  const question: Item = {
    id: 'model-question',
    threadId: of(SWEEP).id,
    kind: 'question',
    state: 'pending',
    text: 'Which warmup lengths should the sweep cover?',
    at: ago(9),
    request: {
      id: 'model-question',
      question: true,
      questions: [
        {
          id: 'lengths',
          question: 'Which warmup lengths should the sweep cover?',
          options: ['2k, 4k and 8k steps', '1k to 16k, doubling', 'Only 4k, with three seeds'],
        },
        {
          id: 'budget',
          question: 'Run each to 20k steps, or stop at the first eval?',
          options: ['To 20k steps', 'Stop at the first eval'],
        },
      ],
    },
  };
  const approval: Item = {
    id: 'model-approval',
    threadId: of(CAPTURE).id,
    kind: 'approval',
    state: 'pending',
    text: 'sbatch --gres=gpu:8 scripts/capture_nan.sbatch',
    at: ago(34),
    request: { id: 'model-approval-request', question: false },
  };
  // Decisions a thread that acts for the user posts: each puts a question that
  // does not pause the thread into its transcript, as `ask_question` does.
  const asked = (id: string, owner: string, text: string, options: string[]): Item => ({
    id,
    threadId: of(owner).id,
    kind: 'question',
    state: 'pending',
    text,
    at: ago(150),
    request: { id, question: true, blocking: false, questions: [{ id, question: text, options }] },
  });
  const launch = asked('model-decision-launch', CAPTAIN, 'Launch the 512-GPU run tonight?', [
    'Launch tonight',
    'Wait for the eval gate',
  ]);
  const fallback = asked(
    'model-decision-fallback',
    TOKENIZE,
    'Keep the byte-level fallback in tokenizer v2?',
    ['Keep it', 'Drop it'],
  );
  const pooled = asked(
    'model-decision-pooled',
    HELD_OUT,
    'Report perplexity per language or pooled?',
    ['Per language', 'Pooled', 'Both'],
  );
  const items = [question, approval, launch, fallback, pooled];
  const entries: Entry[] = items.map((item, index) => ({
    tbl: 'items',
    key: JSON.stringify([item.threadId, item.id]),
    thread: item.threadId,
    seq: rows.through + index + 1,
    row: { seq: rows.through + index + 1, body: item },
  }));
  const need = (
    id: string,
    kind: NeedsHuman['kind'],
    owner: string,
    title: string,
    minutes: number,
    more: Partial<NeedsHuman> = {},
  ): NeedsHuman => ({
    id: `model-need-${id}`,
    kind,
    dismissed: false,
    version: 'lab',
    title,
    url: `thread:${of(owner).id}`,
    threadId: of(owner).id,
    threadTitle: owner,
    since: ago(minutes),
    ...more,
  });
  return {
    rows: {
      ...rows,
      entries: [...rows.entries, ...entries],
      through: rows.through + entries.length,
    },
    needs: [
      need('question', 'question', SWEEP, question.text, 9, { itemId: question.id }),
      need('approval', 'approval', CAPTURE, approval.text, 34, { itemId: approval.id }),
      need('pr', 'pr_approval', REPRO, 'Clip gradients before the scaler step', 52, {
        declaredKind: 'pr_approval',
        url: `${REPO}/pull/412`,
        action: 'merge',
      }),
      need('action', 'decision', CAPTAIN, 'Renew the GPU reservation for next week', 95, {
        declaredKind: 'action',
        body: '1. Open the cluster’s reservations page.\n2. Extend the 64-GPU block through Friday.\n3. Paste the new reservation id here.',
        due: new Date(Date.now() + 2 * 24 * 60 * MINUTE).toISOString(),
      }),
      need('launch', 'decision', CAPTAIN, launch.text, 150, {
        declaredKind: 'decision',
        itemId: launch.id,
        question: launch,
        blockedOn: 'Say whether the run starts tonight.',
        context: `The 64-GPU rehearsal passed save, eval and a bit-exact restore. The cluster is free tonight, and another group has it from tomorrow until Thursday. The eval gate in [#416](${REPO}/pull/416) would catch a bad tokenizer build before the first checkpoint, and it lands tomorrow.`,
        recommendation: 'Launch tonight',
        priority: 'p0',
      }),
      need('fallback', 'decision', TOKENIZE, fallback.text, 150, {
        declaredKind: 'decision',
        itemId: fallback.id,
        question: fallback,
        blockedOn: 'Either answer lets the thread go on.',
        context:
          'The fallback covers rare identifiers at a cost of 0.4% more tokens on held-out code. Without it, one file in 900 has a token the vocabulary cannot spell.',
        recommendation: 'Keep it',
        priority: 'p1',
      }),
      need('pooled', 'decision', HELD_OUT, pooled.text, 150, {
        declaredKind: 'decision',
        itemId: pooled.id,
        question: pooled,
        blockedOn: 'Pick what the weekly report shows.',
        context:
          'A pooled number hid last week’s regression on Rust behind a gain on Python. Per language is five numbers where pooled is one.',
        recommendation: 'Per language',
        priority: 'p3',
      }),
      need('dismissed', 'decision', CAPTAIN, 'Rename the run directory?', 300, {
        declaredKind: 'decision',
        dismissed: true,
      }),
    ],
  };
}

/** The team's pull requests: one in each group, the first ready to merge with its checks, and one merged. */
export function modelPrs(threads: Thread[]): PrIndex {
  // Checked just now, so the lab shows each state as current and not stale.
  const checked = new Date(Date.now() - 20_000).toISOString();
  const pr = (
    number: number,
    owner: string,
    title: string,
    branch: string,
    extra: Partial<PullRequest>,
  ) =>
    ({
      id: `model-pr-${number}`,
      threadId: titled(threads, owner).id,
      url: `${REPO}/pull/${number}`,
      title,
      number,
      state: 'OPEN',
      isDraft: false,
      headRefName: `river-pilot/${branch}`,
      headRefOid: '',
      baseRefName: 'main',
      reviewDecision: '',
      checks: 'passed',
      mergeable: 'MERGEABLE',
      mergedAt: null,
      lastCheckedAt: checked,
      error: null,
      ...extra,
    }) satisfies PullRequest;
  const check = (name: string, state: 'passed' | 'failed' | 'pending') => ({
    name,
    state,
    link: `${REPO}/actions/${name}`,
  });
  return {
    threads: threads.map(({ id, title }) => ({ id, title })),
    prs: [
      pr(412, REPRO, 'Clip gradients before the scaler step', 'clip-before-scaler', {
        readyToMerge: true,
        reviewDecision: 'APPROVED',
        checkDetails: [
          check('unit', 'passed'),
          check('train-smoke', 'passed'),
          check('eval-gate', 'passed'),
        ],
      }),
      pr(415, LOADER, 'Shuffle shards across workers', 'shuffle-shards', {
        isDraft: true,
        checks: 'failed',
        checkDetails: [check('train-smoke', 'failed'), check('unit', 'passed')],
      }),
      pr(414, HELD_OUT, 'Document the held-out split', 'held-out-split', {
        reviewDecision: 'CHANGES_REQUESTED',
      }),
      pr(411, TOKENIZE, 'Tokenizer v2: byte-level fallback', 'tokenizer-fallback', {
        reviewDecision: 'APPROVED',
        mergeQueue: { state: 'queued', position: 2, entryState: 'QUEUED', enqueuedAt: checked },
      }),
      pr(416, EVALS, 'Gate merges on held-out perplexity', 'eval-gate', {
        reviewDecision: 'REVIEW_REQUIRED',
      }),
      pr(409, EVALS, 'Add the long-context eval suite', 'long-context-suite', {
        state: 'MERGED',
        mergedAt: checked,
      }),
    ],
  };
}

/** What the status bar and the Overview count for the team. */
export const modelStatus: StatusActivity = {
  ...emptyStatus,
  stats: {
    ...emptyStatus.stats,
    threads: { running: 6, waiting: 1, idle: 3, failed: 0 },
    warpsActive: 1,
    prs: { open: 5, green: 3, awaitingApproval: 1 },
  },
};
