import type { Batch, Entry } from '../../rows';
import type { TranscriptPage } from '../../transcripts';
import type { Item, NeedsHuman, Thread } from '../../types';
import { build, type Built, type Sample, type SampleWarp } from './populated';

/**
 * An ML lab at full stretch, written by hand: thirteen warps and about 130
 * threads, some forty of them in flight. A Chief of Staff sits in a Staff warp
 * with four standing helpers; four leads each hand work to subthreads; the rest
 * pretrain a code model, hunt a NaN, run evals, rebuild data, serve, schedule
 * GPUs, cut a release and write it all up. `flightSim.ts` keeps it moving, and
 * takes what happens next from here: the tasks a thread picks up, what it stops
 * to ask, the decisions the Chief of Staff posts, and the steps of the thread
 * the scene opens on. Every other conversation is still the sample project's.
 * Not recorded from a host.
 */
const MINUTE = 60_000;
const ago = (minutes: number) => new Date(Date.now() - minutes * MINUTE).toISOString();
const later = (minutes: number) => new Date(Date.now() + minutes * MINUTE).toISOString();

export const FLIGHT_CHIEF = 'flight-chief';
/** The thread the scene opens on, in the middle of a turn the simulation never ends. */
export const FLIGHT_OPEN = 'flight-nan-0';
const STAFF = 'flight-staff';

/** How a thread stands as the scene opens. */
type Stand = 'running' | 'unread' | 'idle' | 'failed' | 'approval' | 'question';
/** How a subthread stands with its lead: at work, reported and not yet read, or accepted. */
type Handed = 'working' | 'ready' | 'finished';

/** What a thread stops to ask the user: leave to run a command, or a choice. */
export type FlightAsk =
  | { kind: 'approval'; command: string; description: string }
  | { kind: 'question'; question: string; options: string[] };

/** One warp's work. */
interface Wing {
  key: string;
  name: string;
  /** Its colour's place in the palette. */
  color: number;
  /** A thread that hands its work to subthreads: what they are on, and what they take next. */
  lead?: { title: string; children: [title: string, stand: Handed][]; next: string[] };
  /** Its other threads as the scene opens. */
  threads: [title: string, stand: Stand][];
  /** What an idle thread of it takes up next. */
  next: string[];
  /** What a thread of it stops to ask: an approval, then a question. */
  asks: [FlightAsk, FlightAsk];
}

const approval = (command: string, description: string): FlightAsk => ({
  kind: 'approval',
  command,
  description,
});
const question = (text: string, ...options: string[]): FlightAsk => ({
  kind: 'question',
  question: text,
  options,
});

const wings: Wing[] = [
  {
    key: 'pretraining',
    name: 'Pretraining',
    color: 1,
    lead: {
      title: 'Launch run 14 on 512 GPUs',
      children: [
        ['Rehearse save and restore', 'working'],
        ['Warm the shard cache', 'working'],
        ['Hold the eval gate at step 2k', 'working'],
        ['Verify the tokenizer build', 'working'],
        ['Check the learning-rate schedule', 'ready'],
        ['Reserve the checkpoint store', 'finished'],
      ],
      next: [
        'Compare loss against run 13',
        'Profile the input pipeline',
        'Watch gradient norms through warmup',
        'Confirm the seed and config hash',
        'Dry-run the restart script',
        'Measure step time at 64 GPUs',
        'Check the mixed-precision flags',
        'Validate a resume from step 0',
      ],
    },
    threads: [
      ['Sweep warmup from 2k to 8k steps', 'running'],
      ['Loss baseline at 40k steps', 'unread'],
      ['Gradient accumulation in the trainer', 'idle'],
      ['Checkpoint averaging experiment', 'failed'],
    ],
    next: [
      'Cosine schedule with restarts',
      'Halve the batch on long files',
      'Dropout on the embeddings',
      'Weight decay for the output head',
      'Throughput with packed sequences',
      'Label-smoothing ablation',
      'Loss scaling in mixed precision',
      'Learning-rate range test',
    ],
    asks: [
      approval(
        './launch.sh --config configs/run14.yaml --gpus 64 --steps 2000',
        'Rehearse run 14 on 64 GPUs for 2,000 steps',
      ),
      question(
        'Stop each arm of the warmup sweep at its first eval, or run all of them to 20k steps?',
        'Stop at the first eval',
        'Run to 20k steps',
      ),
    ],
  },
  {
    key: 'nan',
    name: 'NaN hunt',
    color: 4,
    threads: [
      ['Bisect the NaN at step 41k', 'running'],
      ['Two-GPU repro of the NaN', 'running'],
      ['Capture activations at the fault', 'running'],
      ['Replay step 41,012 in full precision', 'unread'],
      ['Audit the gradient scaler', 'approval'],
      ['Empty rows in the attention mask', 'idle'],
      ['Diff the optimizer state against run 13', 'failed'],
      ['Clip logits before the softmax', 'unread'],
      ['Regression test for fp16 overflow', 'idle'],
      ['Scan the batch at step 41,012', 'running'],
    ],
    next: [
      'Trace the overflow to layer 19',
      'Loss scaling at 4,096',
      'Fuzz the attention bias',
      'Rerun at half the learning rate',
      'Compare against the fp32 reference',
      'Position-embedding norms by step',
      'Zero-length rows in the mask',
      'Overflow guard in the softmax',
    ],
    asks: [
      approval(
        'python -m debug.replay --from ckpt/step-40000 --steps 1100 --detect-anomaly',
        'Replay steps 40,000 to 41,100 with anomaly detection on',
      ),
      question(
        'The repro needs run 14’s data order. Reuse its shuffle seed?',
        'Reuse the seed',
        'Draw a new one',
      ),
    ],
  },
  {
    key: 'evals',
    name: 'Evals',
    color: 3,
    lead: {
      title: 'Nightly eval sweep',
      children: [
        ['Long-context suite', 'working'],
        ['Bug-repair suite', 'working'],
        ['Docstring-to-code suite', 'working'],
        ['Multi-file edit suite', 'working'],
        ['Test-writing suite', 'working'],
        ['Refactoring suite', 'ready'],
      ],
      next: [
        'Type-inference suite',
        'Code-review suite',
        'Shell-task suite',
        'Query-writing suite',
        'Config-repair suite',
        'Rerun the flaky cases',
        'Score the held-out split',
        'Aggregate the nightly table',
      ],
    },
    threads: [
      ['Perplexity by language', 'unread'],
      ['Held-out split for the eval gate', 'idle'],
      ['Regression check against last week', 'running'],
    ],
    next: [
      'Seed variance on the repair suite',
      'Timeout for the sandbox runner',
      'Find leaked test cases',
      'Partial credit on multi-file edits',
      'Score by repository age',
      'Read 50 failures by hand',
      'Latency of the scorer',
      'Confidence intervals in the table',
    ],
    asks: [
      approval(
        'python -m evals.run --suite repair --split heldout --workers 32',
        'Score the bug-repair suite on the held-out split',
      ),
      question('Report pass rates per language or pooled?', 'Per language', 'Pooled', 'Both'),
    ],
  },
  {
    key: 'data',
    name: 'Data pipeline',
    color: 2,
    lead: {
      title: 'Rebuild the training shards',
      children: [
        ['Shards 000 to 127', 'working'],
        ['Shards 128 to 255', 'working'],
        ['Shards 256 to 383', 'working'],
        ['Shards 384 to 511', 'working'],
        ['Verify shard checksums', 'ready'],
        ['Near-duplicate pass', 'finished'],
      ],
      next: [
        'Shards 512 to 639',
        'Shards 640 to 767',
        'Rebalance by language',
        'Drop files over 1 MB',
        'Strip generated code',
        'Recount tokens per shard',
        'Spot-check 200 samples',
        'Publish the shard index',
      ],
    },
    threads: [
      ['Dedup the crawl', 'running'],
      ['Loader throughput on memory-mapped shards', 'unread'],
      ['Shuffle shards across workers', 'failed'],
    ],
    next: [
      'Backfill missing licenses',
      'Detect vendored dependencies',
      'Comments in other languages',
      'Filter minified files',
      'Audit a sample of 500 files',
      'Shard index for the loader',
      'Language mix against the target',
      'Tests split from their sources',
    ],
    asks: [
      approval(
        'python -m data.rebuild --shards 128-255 --overwrite',
        'Rebuild shards 128 to 255 in place',
      ),
      question(
        'Drop files with no license at all, or keep them out of the main split only?',
        'Drop them',
        'Keep them in a side split',
      ),
    ],
  },
  {
    key: 'tokenizer',
    name: 'Tokenizer',
    color: 7,
    threads: [
      ['Train tokenizer v3 on the new crawl', 'running'],
      ['Byte-level fallback for rare identifiers', 'question'],
      ['Tokens per line by language', 'unread'],
      ['Whitespace in indentation', 'running'],
      ['Merge-table size sweep', 'idle'],
      ['Round-trip test on 10k files', 'unread'],
      ['Special tokens for file boundaries', 'idle'],
      ['Compare v2 and v3 on held-out code', 'unread'],
      ['Normalize line endings', 'idle'],
    ],
    next: [
      'Unused merges in the vocabulary',
      'Encode speed on long lines',
      'Detokenize edge cases',
      'Token budget for long files',
      'Offsets for the highlighter',
      'Tabs against spaces',
      'Numeric literals as one token',
      'Vocabulary overlap with v2',
    ],
    asks: [
      approval(
        'python -m tok.train --vocab 64000 --input shards/sample-2pct',
        'Train tokenizer v3 on a 2% sample',
      ),
      question('Keep the byte-level fallback for rare identifiers?', 'Keep it', 'Drop it'),
    ],
  },
  {
    key: 'serving',
    name: 'Serving',
    color: 0,
    threads: [
      ['Batching window for completions', 'running'],
      ['Reuse cached state across turns', 'running'],
      ['p99 latency under burst load', 'unread'],
      ['8-bit quantization check', 'unread'],
      ['Backpressure when streaming', 'idle'],
      ['Canary at 5% of traffic', 'idle'],
      ['Cold start of a new replica', 'unread'],
      ['Token-rate limiter', 'idle'],
      ['Fallback when a replica drains', 'failed'],
      ['Load test at 2k requests a second', 'idle'],
    ],
    next: [
      'Speculative decoding trial',
      'Trim the warm pool overnight',
      'Tracing for slow completions',
      'Pin the runtime version',
      'Shadow traffic to the new build',
      'Timeouts on long prompts',
      'Autoscaling thresholds for replicas',
      'Stop sequences when streaming',
    ],
    asks: [
      approval(
        './deploy.sh canary --build 0.9.0-rc2 --traffic 5',
        'Send 5% of traffic to the release candidate',
      ),
      question('Batch completions for 8 ms or for 20 ms?', '8 ms', '20 ms', 'Measure both first'),
    ],
  },
  {
    key: 'gpus',
    name: 'GPU scheduling',
    color: 8,
    threads: [
      ['Pack small jobs onto shared nodes', 'running'],
      ['Preemption policy for eval jobs', 'running'],
      ['Reservation calendar for next week', 'unread'],
      ['Drain node group B', 'idle'],
      ['Queue wait by team', 'idle'],
      ['Fair-share weights', 'unread'],
      ['Detect stuck jobs', 'unread'],
      ['Fallback to spare capacity', 'idle'],
      ['Checkpoint when preempted', 'idle'],
      ['Idle GPU report', 'failed'],
    ],
    next: [
      'Bin-packing for 2-GPU jobs',
      'Requeue after a node fails',
      'Priority classes by team',
      'Capacity forecast for next month',
      'Evict jobs idle for an hour',
      'Health check before scheduling',
      'Overlapping reservations report',
      'Alerts on queue time',
    ],
    asks: [
      approval(
        './cluster.sh drain --group b --grace 15m',
        'Drain node group B before the driver upgrade',
      ),
      question(
        'May eval jobs be preempted while run 14 launches?',
        'Preempt them',
        'Leave them running',
      ),
    ],
  },
  {
    key: 'release',
    name: 'Release',
    color: 6,
    lead: {
      title: 'Cut release 0.9',
      children: [
        ['Freeze the dependency set', 'working'],
        ['Build the release artifacts', 'working'],
        ['Run the smoke suite', 'working'],
        ['Draft the release notes', 'ready'],
        ['Stage the canary', 'finished'],
      ],
      next: [
        'Sign the artifacts',
        'Tag the release candidate',
        'Check the upgrade path from 0.8',
        'Update the version table',
        'Copy the weights to the mirror',
        'Collect the license notices',
        'Proofread the release notes',
      ],
    },
    threads: [
      ['Rollback drill', 'unread'],
      ['Flaky smoke test on the nightly build', 'running'],
      ['Reproducible build check', 'idle'],
      ['Pin the compiler version', 'unread'],
    ],
    next: [
      'Verify the rollback path',
      'Checksums for every artifact',
      'Announce the freeze window',
      'Smoke test on a clean machine',
      'Trim the bundle size',
      'Release notes from merged work',
      'Dry run of the publish step',
      'Version bump across packages',
    ],
    asks: [
      approval('./release.sh tag 0.9.0-rc2 --push', 'Tag and push release candidate 2'),
      question(
        'Ship 0.9 with the old tokenizer, or wait for v3?',
        'Ship with the old one',
        'Wait for v3',
      ),
    ],
  },
  {
    key: 'docs',
    name: 'Docs',
    color: 9,
    threads: [
      ['Runbook: restarting a failed run', 'running'],
      ['Model card for 0.9', 'unread'],
      ['Eval methodology page', 'idle'],
      ['Onboarding guide for new researchers', 'unread'],
      ['Glossary of training terms', 'idle'],
      ['Diagram of the data pipeline', 'idle'],
      ['Style guide for release notes', 'idle'],
      ['Reference for the serving endpoint', 'unread'],
      ['Broken links in the handbook', 'failed'],
    ],
    next: [
      'Troubleshooting: out of memory',
      'How to read the loss dashboard',
      'Data card for the crawl',
      'Tutorial: a first fine-tune',
      'Architecture overview',
      'Style pass on the handbook',
      'Examples for the eval harness',
      'Questions about the scheduler',
    ],
    asks: [
      approval('./site.sh publish --section handbook', 'Publish the handbook section'),
      question(
        'Should the runbook cover a restart from a corrupt checkpoint?',
        'Yes, add it',
        'Link to the incident notes',
      ),
    ],
  },
  {
    key: 'tuning',
    name: 'Fine-tuning',
    color: 10,
    threads: [
      ['Instruction tuning on code review', 'running'],
      ['Adapter rank sweep', 'running'],
      ['Data mix for the repair task', 'unread'],
      ['Early stopping on held-out loss', 'idle'],
      ['Merge adapters into the base weights', 'unread'],
      ['Forgetting check after tuning', 'idle'],
      ['Curriculum by file length', 'idle'],
      ['Distill into the small model', 'unread'],
      ['Prompt format ablation', 'idle'],
      ['Evaluate on unseen repositories', 'failed'],
    ],
    next: [
      'Low-rank adapters on attention only',
      'Replay buffer of pretraining data',
      'Learning-rate warmup for adapters',
      'Task mix: review and repair',
      'Stop at the best held-out step',
      'Freeze the lower layers',
      'Batch size against quality',
      'Tune on the newest repositories',
    ],
    asks: [
      approval(
        'python -m tune.run --config configs/review-adapter.yaml --gpus 8',
        'Start the code-review adapter on 8 GPUs',
      ),
      question('Adapter rank 16 or 64 for the repair task?', 'Rank 16', 'Rank 64', 'Sweep both'),
    ],
  },
  {
    key: 'watch',
    name: 'Observability',
    color: 11,
    threads: [
      ['Per-layer norms on the loss dashboard', 'running'],
      ['Alert on stalled steps', 'unread'],
      ['Trace a slow loader worker', 'idle'],
      ['Log sampling for long runs', 'idle'],
      ['Disk pressure on the checkpoint volume', 'unread'],
      ['Clean up metric names', 'idle'],
      ['Heartbeat for eval workers', 'unread'],
      ['GPU memory fragmentation report', 'idle'],
      ['Retention for run logs', 'idle'],
    ],
    next: [
      'Loader latency per shard',
      'Alert on diverging loss',
      'Memory per worker over time',
      'Dashboards for the eval sweep',
      'Trace ids in training logs',
      'Disk usage by run',
      'Step-time histogram',
      'Quiet the noisy alerts',
    ],
    asks: [
      approval('./alerts.sh apply rules/stalled-steps.yaml', 'Turn on the stalled-step alert'),
      question('Keep run logs for 30 days or for 90?', '30 days', '90 days'),
    ],
  },
  {
    key: 'research',
    name: 'Research',
    color: 12,
    threads: [
      ['Sparse attention on long files', 'running'],
      ['Retrieval over the repository graph', 'unread'],
      ['Scaling-law fit at three sizes', 'unread'],
      ['Contrastive pretraining on commits', 'idle'],
      ['Fill-in-the-middle objective', 'idle'],
      ['Syntax-aware masking', 'unread'],
      ['Mixture-of-experts feasibility', 'idle'],
      ['Longer context by chunked training', 'idle'],
      ['Depth against width at a fixed size', 'failed'],
      ['Reading notes: code models', 'idle'],
    ],
    next: [
      'Relative position ablation',
      'Attention span by layer',
      'Probe for syntax in layer 8',
      'Shared embeddings across languages',
      'Loss by token type',
      'A smaller model on the same data',
      'Copy mechanism for identifiers',
      'Pretraining on diffs',
    ],
    asks: [
      approval(
        'python -m train.small --config configs/sparse-attn.yaml --gpus 4',
        'Train the sparse-attention probe on 4 GPUs',
      ),
      question(
        'Fit the scaling law on three sizes, or wait for the fourth?',
        'Fit on three',
        'Wait for the fourth',
      ),
    ],
  },
];

const warpOf = (wing: Wing) => `flight-${wing.key}`;
const leadOf = (wing: Wing) => `flight-${wing.key}-lead`;

/** Work nobody has started: held in the backlog. */
const backlog: [title: string, wing: string, patch: Partial<Thread>][] = [
  ['Try a larger context window', 'research', { draft: 'Start from the 16k config' }],
  ['Move eval caches to the new store', 'evals', { hold: 'After the nightly sweep' }],
  ['Rewrite the launcher as one file', 'pretraining', {}],
  ['Survey: what slows researchers down', 'docs', {}],
  ['Automate the weekly report', 'watch', { hold: 'Waiting for the dashboard' }],
  ['License review for the new crawl', 'data', {}],
  ['A second tokenizer for prose', 'tokenizer', {}],
];

/** A decision the Chief of Staff posts: a question that does not pause it, with its brief. */
export interface FlightDecision {
  id: string;
  question: string;
  options: string[];
  /** The warp whose lead, or first thread, the decision is about. */
  about: string;
  blockedOn: string;
  context: string;
  recommendation: string;
  priority: NonNullable<NeedsHuman['priority']>;
}

/** The first four are open as the scene opens; the simulation settles them and posts the rest in turn. */
const decisions: FlightDecision[] = [
  {
    id: 'flight-decision-launch',
    question: 'Launch run 14 on all 512 GPUs tonight?',
    options: ['Launch tonight', 'Wait for the eval gate'],
    about: 'pretraining',
    blockedOn: 'Say whether the run starts tonight.',
    context:
      'The 64-GPU rehearsal passed save, eval and a bit-exact restore. The cluster is free tonight, and another group has it from tomorrow until Thursday. The eval gate would catch a bad tokenizer build before the first checkpoint, and it lands tomorrow.',
    recommendation: 'Launch tonight',
    priority: 'p0',
  },
  {
    id: 'flight-decision-regression',
    question: 'Hold release 0.9 for the bug-repair regression?',
    options: ['Hold the release', 'Ship and track it'],
    about: 'release',
    blockedOn: 'Say whether 0.9 waits.',
    context:
      'The nightly sweep has bug-repair down 1.8 points against last week, on one seed. Two more seeds finish in about an hour. Every other suite is level or up.',
    recommendation: 'Hold the release',
    priority: 'p1',
  },
  {
    id: 'flight-decision-shards',
    question: 'Spend 300 GPU-hours to rebuild every shard with the license filter?',
    options: ['Rebuild all of them', 'Only the shards run 14 reads first'],
    about: 'data',
    blockedOn: 'Approve the spend.',
    context:
      'The filter drops 2.1% of files. Rebuilding only the first 128 shards costs 40 GPU-hours and covers the first 60k steps of run 14; the rest can follow while it trains.',
    recommendation: 'Only the shards run 14 reads first',
    priority: 'p2',
  },
  {
    id: 'flight-decision-fallback',
    question: 'Keep the byte-level fallback in tokenizer v3?',
    options: ['Keep it', 'Drop it'],
    about: 'tokenizer',
    blockedOn: 'Either answer lets the tokenizer build go on.',
    context:
      'The fallback covers rare identifiers at a cost of 0.4% more tokens on held-out code. Without it, one file in 900 has a token the vocabulary cannot spell.',
    recommendation: 'Keep it',
    priority: 'p2',
  },
  {
    id: 'flight-decision-preempt',
    question: 'Preempt eval jobs for two hours while run 14 launches?',
    options: ['Preempt for two hours', 'Leave them running'],
    about: 'gpus',
    blockedOn: 'Say whether the launch may take the eval nodes.',
    context:
      'The launch needs 512 GPUs and 486 are free. The nightly sweep holds the other 26 and would finish two hours later if it is paused.',
    recommendation: 'Preempt for two hours',
    priority: 'p1',
  },
  {
    id: 'flight-decision-canary',
    question: 'Move the canary from 5% of traffic to 25%?',
    options: ['Go to 25%', 'Hold at 5%'],
    about: 'serving',
    blockedOn: 'Approve the next step of the rollout.',
    context:
      'Six hours at 5%: p99 latency is 4% better than the current build and the error rate is the same. The batching change is still being measured.',
    recommendation: 'Go to 25%',
    priority: 'p2',
  },
  {
    id: 'flight-decision-clamp',
    question: 'Land the logit clamp on main before the NaN is fully explained?',
    options: ['Land it now', 'Wait for the bisect'],
    about: 'nan',
    blockedOn: 'Say whether the fix may merge.',
    context:
      'Clamping attention logits removes the overflow at step 41,012 on all three seeds. The bisect has not yet shown why they grow there; that may take another day.',
    recommendation: 'Land it now',
    priority: 'p1',
  },
  {
    id: 'flight-decision-card',
    question: 'Publish the model card before the eval rerun finishes?',
    options: ['Publish with a note', 'Wait for the rerun'],
    about: 'docs',
    blockedOn: 'Pick when the card goes out.',
    context:
      'The card is written and reviewed. Its bug-repair number is the one under question; a note would say it is being rerun.',
    recommendation: 'Wait for the rerun',
    priority: 'p3',
  },
  {
    id: 'flight-decision-reservation',
    question: 'Extend the GPU reservation through Friday?',
    options: ['Extend it', 'Let it lapse'],
    about: 'gpus',
    blockedOn: 'The reservation ends tomorrow at noon.',
    context:
      'Run 14 needs the block until Friday morning if it launches tonight. Extending costs nothing unless another group is refused, and none has asked.',
    recommendation: 'Extend it',
    priority: 'p2',
  },
];

/** One thing the open thread does next: a thought, a tool call, or a line to the user. */
export type FlightStep =
  | { kind: 'thought'; text: string }
  | { kind: 'line'; text: string }
  | {
      kind: 'tool';
      name: string;
      arguments: Record<string, unknown>;
      output: string;
      /** How long the call runs, in seconds. */
      seconds: number;
    };

const thought = (text: string): FlightStep => ({ kind: 'thought', text });
const line = (text: string): FlightStep => ({ kind: 'line', text });
const command = (
  shell: string,
  description: string,
  output: string,
  seconds: number,
): FlightStep => ({
  kind: 'tool',
  name: 'bash',
  arguments: { command: shell, description },
  output,
  seconds,
});
const reads = (path: string, output: string): FlightStep => ({
  kind: 'tool',
  name: 'read_file',
  arguments: { path, limit: 120 },
  output,
  seconds: 1,
});

const thousands = (value: number) => value.toLocaleString('en-US');

/** How many steps one pass over a layer takes. */
const PASS = 12;

/**
 * The open thread's `n`th step. It bisects the NaN layer by layer and seed by
 * seed, so the same twelve kinds of step come round with other numbers in
 * them, and the hunt never ends.
 */
export function flightStep(n: number): FlightStep {
  const pass = Math.floor(n / PASS);
  const layer = 12 + ((pass * 5) % 12);
  const seed = 1 + (pass % 3);
  const step = 41_012 - (pass % 4);
  const peak = thousands(65_504 + ((pass * 7919) % 9000));
  switch (n % PASS) {
    case 0:
      return thought(
        `**Layer ${layer} next**\n\nIts norms are the next to leave the band before step ${thousands(step)}. If the logits there are finite one step earlier, the fault starts in this layer and not below it.`,
      );
    case 1:
      return reads(
        `runs/14/norms/layer-${layer}.csv`,
        `step,mean,max\n${step - 2},11.8,412.0\n${step - 1},12.4,3890.5\n${step},nan,inf`,
      );
    case 2:
      return command(
        `python -m debug.replay --from ckpt/step-41000 --to ${step} --watch layer${layer}`,
        `Replay to step ${thousands(step)} watching layer ${layer}`,
        `step ${step - 2} max|logit| 8.1e3\nstep ${step - 1} max|logit| 3.9e4\nstep ${step} max|logit| inf\nfirst non-finite value: layer${layer}.attn.scores`,
        4,
      );
    case 3:
      return line(
        `Layer ${layer} is finite through step ${thousands(step - 1)}. Its attention logits reach ${peak} at step ${thousands(step)}, past the largest value fp16 can hold.`,
      );
    case 4:
      return {
        kind: 'tool',
        name: 'search',
        arguments: { query: 'fp16|loss_scale|\\.half\\(', paths: ['train/'], max_results: 40 },
        output: `train/amp.py:18:    with mixed_precision(enabled=config.fp16):\ntrain/amp.py:41:    loss_scale = scaler.update(loss)\ntrain/attention.py:${60 + layer}:    scores = scores.half()`,
        seconds: 1,
      };
    case 5:
      return thought(
        '**Where the scaler looks**\n\nThe scaler only guards the loss. The overflow is in the forward pass, before any gradient exists, so nothing downstream can catch it.',
      );
    case 6:
      return command(
        `python -m debug.replay --from ckpt/step-41000 --to ${step + 88} --seed ${seed} --fp32-attention`,
        `The same replay on seed ${seed}, attention in fp32`,
        `step ${step} loss 2.3187\nstep ${step + 44} loss 2.3141\nstep ${step + 88} loss 2.3102\nno non-finite values`,
        5,
      );
    case 7:
      return line(
        `With attention in fp32 the replay passes step ${thousands(step)} on seed ${seed} and stays finite for the next 88 steps.`,
      );
    case 8:
      return pass % 3 === 0
        ? {
            kind: 'tool',
            name: 'edit_file',
            arguments: {
              path: 'tests/test_overflow.py',
              old_string: `    layers = [${layer - 1}]`,
              new_string: `    layers = [${layer - 1}, ${layer}]`,
            },
            output: 'Edited tests/test_overflow.py (1 replacement)',
            seconds: 1,
          }
        : reads(
            'train/attention.py',
            `${58 + layer}|    scores = q @ k.transpose(-2, -1)\n${59 + layer}|    scores = scores / math.sqrt(d_head)\n${60 + layer}|    scores = scores.half()`,
          );
    case 9:
      return command(
        `./test.sh overflow --layer ${layer} --seed ${seed}`,
        `Run the overflow test for layer ${layer}`,
        `test_logits_finite[layer${layer}] ... ok\ntest_restore_bit_exact ... ok\n2 passed in ${3 + (pass % 4)}.${(pass * 37) % 90}s`,
        3,
      );
    case 10:
      return thought(
        `**Seed ${seed} is done**\n\nTwo layers below ${layer} still have to be ruled out before I can say it is the first to fail.`,
      );
    default:
      return line(
        `Layer ${layer}, seed ${seed}: the fault repeats at step ${thousands(step)} and is gone with attention in fp32. I am moving one layer on.`,
      );
  }
}

/** How many of its steps the open thread has taken as the scene opens. */
export const FLIGHT_STEPS_TAKEN = 20;

/**
 * The open thread's `n`th step as its transcript holds it, at place `seq`:
 * done at `doneAt`, or still running without one, as a tool call is until it
 * answers.
 */
export function stepItem(
  n: number,
  step: FlightStep,
  seq: number,
  at: string,
  doneAt?: string,
): Item {
  const base = {
    id: `flight-step-${n}`,
    threadId: FLIGHT_OPEN,
    seq,
    at,
    doneAt,
    state: doneAt ? ('complete' as const) : ('running' as const),
    display: 'reply' as const,
  };
  if (step.kind === 'thought') return { ...base, kind: 'reasoning', text: step.text };
  if (step.kind === 'line') return { ...base, kind: 'assistant', text: step.text };
  const call = `${step.name} ${JSON.stringify(step.arguments)}`;
  return {
    ...base,
    kind: 'tool',
    text: doneAt ? `${call}\n${step.output}` : call,
    tool: {
      name: step.name,
      arguments: step.arguments,
      ...(doneAt ? { output: step.output } : {}),
    },
  };
}

/** The open thread's conversation so far: the request, and the steps already taken. */
function openPage(): TranscriptPage {
  // The last step ended two seconds ago; each before it took about seven.
  const at = (n: number) =>
    new Date(Date.now() - 2000 - (FLIGHT_STEPS_TAKEN - n) * 7000).toISOString();
  const request =
    'Run 14 went NaN at step 41,012. Find the first bad activation and what changed before it. Work from the step-41k checkpoint and leave the main run alone.';
  const asked: Item = {
    id: 'flight-request',
    threadId: FLIGHT_OPEN,
    kind: 'user',
    state: 'complete',
    display: 'reply',
    seq: 1,
    at: at(-1),
    text: request,
    message: { type: 'text', text: request },
  };
  const steps = Array.from({ length: FLIGHT_STEPS_TAKEN }, (_, n) =>
    stepItem(n, flightStep(n), n + 2, at(n), at(n + 0.6)),
  );
  return { threadId: FLIGHT_OPEN, items: [asked, ...steps], related: [], before: null };
}

/** The open question a waiting thread stops on, as its host writes it. */
export function askItem(threadId: string, ask: FlightAsk, at: string): Item {
  const id = `${threadId}-${ask.kind}`;
  return ask.kind === 'approval'
    ? {
        id,
        threadId,
        kind: 'approval',
        state: 'pending',
        at,
        text: `bash\n${JSON.stringify({ command: ask.command, description: ask.description }, null, 2)}`,
        request: { id, question: false },
      }
    : {
        id,
        threadId,
        kind: 'question',
        state: 'pending',
        at,
        text: ask.question,
        request: {
          id,
          question: true,
          questions: [{ id, question: ask.question, options: ask.options }],
        },
      };
}

/** What Needs you lists for a thread waiting on `item`. */
export function askNeed(thread: Thread, ask: FlightAsk, item: Item): NeedsHuman {
  return {
    id: `flight-need-${item.id}`,
    kind: ask.kind,
    dismissed: false,
    version: item.at ?? '',
    title: ask.kind === 'approval' ? ask.description : ask.question,
    url: `thread:${thread.id}`,
    threadId: thread.id,
    threadTitle: thread.title,
    since: item.at ?? '',
    itemId: item.id,
  };
}

/** A decision as the Chief of Staff's transcript holds it while it is open. */
export function decisionItem(decision: FlightDecision, at: string): Item {
  const { id, question: text, options } = decision;
  return {
    id,
    threadId: FLIGHT_CHIEF,
    kind: 'question',
    state: 'pending',
    display: 'reply',
    at,
    text,
    request: {
      id,
      question: true,
      blocking: false,
      questions: [{ id, question: text, options }],
    },
  };
}

/** What Needs you lists for an open decision, about the lead of the warp it names. */
export function decisionNeed(decision: FlightDecision, item: Item): NeedsHuman {
  const wing = wings.find((each) => each.key === decision.about);
  const about = wing ? (wing.lead ? leadOf(wing) : `${warpOf(wing)}-0`) : FLIGHT_CHIEF;
  return {
    id: `decision:${FLIGHT_CHIEF}:${decision.question}`,
    kind: 'decision',
    declaredKind: 'decision',
    dismissed: false,
    version: item.at ?? '',
    title: decision.question,
    url: `thread:${about}`,
    threadId: FLIGHT_CHIEF,
    threadTitle: 'Chief of Staff',
    since: item.at ?? '',
    itemId: item.id,
    question: item,
    blockedOn: decision.blockedOn,
    context: decision.context,
    recommendation: decision.recommendation,
    priority: decision.priority,
  };
}

/** How many decisions are open as the scene opens. */
const OPEN_DECISIONS = 4;

/**
 * The Chief of Staff's conversation: three leads report in turn, it answers
 * each and posts what needs the user, and the user asks once where things
 * stand.
 */
function chiefPage(open: Item[]): TranscriptPage {
  let seq = 0;
  const base = (id: string) => ({
    id,
    threadId: FLIGHT_CHIEF,
    at: ago(42 - 3 * seq),
    seq: ++seq,
    state: 'complete' as const,
    display: 'reply' as const,
  });
  const from = (id: string, wing: string, text: string): Item => ({
    ...base(id),
    kind: 'peer',
    from: `flight-${wing}-lead`,
    text,
    peer: { kind: 'message' },
  });
  const said = (id: string, text: string): Item => ({ ...base(id), kind: 'assistant', text });
  const user = (id: string, text: string): Item => ({
    ...base(id),
    kind: 'user',
    text,
    message: { type: 'text', text },
  });
  const asked = (index: number): Item => {
    const { at, seq: place } = base('');
    return { ...open[index], at, seq: place };
  };
  const items: Item[] = [
    from(
      'flight-cos-rehearsal',
      'pretraining',
      'Lead → CoS: the 64-GPU rehearsal passed every check: 420 ms a step, save, eval and a bit-exact restore.',
    ),
    said(
      'flight-cos-rehearsal-reply',
      'The run-14 rehearsal passed at 64 GPUs: 420 ms a step, with save, eval and a bit-exact restore. The launch commit is ready.',
    ),
    asked(0),
    from(
      'flight-cos-sweep',
      'evals',
      'Lead → CoS: five of six suites are back. Bug-repair is down 1.8 points on one seed; two more seeds are running.',
    ),
    said(
      'flight-cos-sweep-reply',
      'The nightly sweep is five suites in. **Bug-repair is down 1.8 points** on one seed; the other four are level or up. Two more seeds land in about an hour.',
    ),
    asked(1),
    user('flight-cos-sitrep', 'where does everything stand?'),
    said(
      'flight-cos-sitrep-reply',
      '**Where things stand.**\n\n- **Pretraining:** run 14 is rehearsed and waits on your word to launch.\n- **NaN hunt:** the fault is an fp16 overflow in the attention logits; the bisect is going layer by layer.\n- **Evals:** five suites back, one regression under a second look.\n- **Data pipeline:** four shard ranges rebuilding, checksums behind them.\n- **Release:** 0.9 is frozen and building; the canary is staged.\n- **Serving, GPU scheduling, Docs:** nothing needs you.',
    ),
    from(
      'flight-cos-shards',
      'data',
      'Lead → CoS: the license filter drops 2.1% of files. A full rebuild is 300 GPU-hours; the first 128 shards alone are 40.',
    ),
    said(
      'flight-cos-shards-reply',
      'The license filter is ready. It drops 2.1% of files, and the rebuild can be split so run 14 is never short of clean shards.',
    ),
    asked(2),
    asked(3),
  ];
  return {
    threadId: FLIGHT_CHIEF,
    items,
    related: [],
    before: null,
    latestReplyId: 'flight-cos-shards-reply',
  };
}

/**
 * What the simulation draws on: what comes next, by warp and by lead. A task
 * a thread has finished comes round again once the new ones are taken.
 */
export const flightPlan: {
  /** The tasks an idle thread takes up next, by warp id. */
  next: Record<string, string[]>;
  /** The tasks a lead hands out next, by its thread id. */
  handed: Record<string, string[]>;
  /** What a thread stops to ask, by warp id: an approval, then a question. */
  asks: Record<string, [FlightAsk, FlightAsk]>;
  decisions: FlightDecision[];
} = {
  next: Object.fromEntries(
    wings.map((wing) => [warpOf(wing), [...wing.next, ...wing.threads.map(([title]) => title)]]),
  ),
  handed: Object.fromEntries(
    wings.flatMap(({ lead, ...wing }) =>
      lead
        ? [[leadOf(wing), [...lead.next, ...lead.children.map(([title]) => title)]] as const]
        : [],
    ),
  ),
  asks: Object.fromEntries(wings.map((wing) => [warpOf(wing), wing.asks])),
  decisions,
};

const SOURCES = [
  'Explain the extrema search',
  'Fix formatDuration rounding',
  'Add a third station',
];

/** The models one provider lists, as a host's model list names each. */
const serves = (
  provider: string,
  providerName: string,
  api: 'responses' | 'messages' | 'interactions' | 'chat',
  efforts: string[],
  models: string[],
) =>
  models.map((model) => ({
    api,
    efforts,
    endpoint: provider,
    id: `${provider}/${model}`,
    model,
    owner: provider,
    provider,
    providerName,
  }));

/**
 * What the lab can run: the vendors' models, and what its own stack serves,
 * from the checkpoints it trains to the judges its evals use. Enough
 * providers that the model picker has more of them than it shows side by side.
 */
const models = {
  errors: [],
  models: [
    ...serves(
      'openai',
      'OpenAI',
      'responses',
      ['low', 'medium', 'high', 'xhigh'],
      ['gpt-5.5', 'gpt-5.5-pro'],
    ),
    ...serves(
      'anthropic',
      'Anthropic',
      'messages',
      ['low', 'medium', 'high', 'xhigh'],
      ['claude-haiku-5-5', 'claude-opus-5-5', 'claude-sonnet-5-5'],
    ),
    ...serves(
      'google',
      'Google',
      'interactions',
      ['low', 'medium', 'high'],
      ['gemini-3.1-pro-preview'],
    ),
    ...serves(
      'example',
      'Example',
      'responses',
      ['low', 'medium', 'high'],
      ['model-one', 'model-one-mini', 'model-two', 'model-three'],
    ),
    ...serves(
      'lab',
      'Lab serving',
      'chat',
      ['low', 'high'],
      [
        'run-14-step-41k',
        'run-14-step-40k',
        'run-13-final',
        'run-13-ema',
        'distill-base',
        'distill-small',
        'review-adapter',
        'sparse-attn-4l',
      ],
    ),
    ...serves(
      'local',
      'Local',
      'chat',
      [],
      ['coder-13b-q5', 'coder-7b-q4', 'embed-small', 'rerank-small'],
    ),
    ...serves(
      'evals',
      'Eval farm',
      'chat',
      ['low', 'medium', 'high'],
      ['judge-large', 'judge-small', 'grader-code', 'grader-math', 'red-team-probe'],
    ),
    ...serves(
      'staging',
      'Staging',
      'responses',
      ['low', 'medium', 'high'],
      ['canary-a', 'canary-b', 'last-good', 'shadow'],
    ),
  ],
  providers: ['openai', 'anthropic', 'google', 'example', 'lab', 'local', 'evals', 'staging'],
};

/** A startup call the recording has no answer for, each with the answer of a host with nothing to say. */
const quiet = {
  commands: {
    app_notices: [],
    history_state: { answers: true, record: { state: 'none', id: null, serving: true } },
    release_restart: null,
    suggest_next_message: null,
    take_link: null,
    vendor_sign_ins: [],
  },
  backend: {
    model_route: {
      provider: 'example',
      providerName: 'Example',
      model: 'default',
      baseUrl: 'https://models.example.com/v1',
      api: 'Responses',
      auth: 'session',
    },
    models,
    provider_sharing: { accounts: [], offers: [] },
  },
};

/**
 * `page` with its recorded work gone through three times before it ends as it does, so a sample
 * thread has more to read than a tall window shows at once.
 */
function longer(page: TranscriptPage): TranscriptPage {
  const seqs = page.items.map((item) => item.seq ?? 0);
  const span = Math.max(...seqs) - Math.min(...seqs) + 1;
  const earlier = [2, 1].flatMap((round) => {
    let copy = JSON.stringify(page.items);
    for (const { id } of page.items) copy = copy.replaceAll(`"${id}"`, `"${id}~${round}"`);
    return (JSON.parse(copy) as TranscriptPage['items']).map((item) => ({
      ...item,
      seq: (item.seq ?? 0) - round * span,
    }));
  });
  return { ...page, items: [...earlier, ...page.items] };
}

/** The lab's threads and warps, with what waits on the user, open on a thread in mid-turn. */
export function flightScene<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
  transcripts: Record<string, TranscriptPage>,
  threadReads: Record<string, Record<string, unknown>>,
): Built<S & { needsHuman: NeedsHuman[] }> & {
  commands: Record<string, unknown>;
  backend: Record<string, unknown>;
} {
  const waits: { id: string; ask: FlightAsk }[] = [];
  let count = 0;
  /** Used within the hour, so a quiet thread stays in the list. */
  const recently = () => ago(2 + ((count * 7) % 53));
  const sample = (title: string, patch: Partial<Thread> & { id: string }): Sample => [
    title,
    { lastUsedAt: recently(), reportsTo: FLIGHT_CHIEF, ...patch },
    patch.id === FLIGHT_OPEN ? SOURCES[0] : SOURCES[count++ % SOURCES.length],
  ];
  /** A thread at work; every other one waits on a tool call. */
  const working = (id: string): Partial<Thread> => ({
    status: 'running',
    ...(count % 2 ? { runningTools: [`${id}-tool-0`], waitingOnTools: true } : {}),
  });
  const standing = { persistent: { tickSecs: 3600 } };
  const armed = (minutes: number) => ({
    ...standing,
    sleep: { until: later(minutes), reminder: 'tick', pending: false, tick: true },
  });
  const staff: Sample[] = [
    sample('Chief of Staff', {
      id: FLIGHT_CHIEF,
      warp: STAFF,
      status: 'delegating',
      persistent: { tickSecs: 1800 },
      delegate: true,
      reportsTo: undefined,
      instructions:
        'Run the lab: keep every warp unblocked, read what comes back, and tell me only what needs me.',
    }),
    sample('Janitor', { id: 'flight-staff-janitor', warp: STAFF, ...armed(26) }),
    sample('Pipe cleaner', { id: 'flight-staff-pipes', warp: STAFF, ...armed(9) }),
    sample('Release steward', { id: 'flight-staff-steward', warp: STAFF, ...armed(41) }),
    sample('Triage clerk', {
      id: 'flight-staff-clerk',
      warp: STAFF,
      ...standing,
      ...working('flight-staff-clerk'),
    }),
  ];
  const work = wings.flatMap((wing): Sample[] => {
    const warp = warpOf(wing);
    const lead = wing.lead
      ? [
          sample(wing.lead.title, { id: leadOf(wing), warp, status: 'delegating' }),
          ...wing.lead.children.map(([title, stand], index) => {
            const id = `${warp}-sub-${index}`;
            return sample(title, {
              id,
              warp,
              parent: leadOf(wing),
              delegation: stand === 'ready' ? 'result_ready' : stand,
              ...(stand === 'working' ? working(id) : {}),
            });
          }),
        ]
      : [];
    const own = wing.threads.map(([title, stand], index) => {
      const id = `${warp}-${index}`;
      if (stand === 'approval' || stand === 'question')
        waits.push({ id, ask: wing.asks[stand === 'approval' ? 0 : 1] });
      const state: Partial<Thread> =
        stand === 'running'
          ? working(id)
          : stand === 'unread'
            ? { unread: true }
            : stand === 'failed'
              ? { status: 'failed' }
              : stand === 'idle'
                ? {}
                : { status: 'waiting' };
      return sample(title, { id, warp, ...state });
    });
    return [...lead, ...own];
  });
  const held = backlog.map(([title, wing, patch], index) =>
    sample(title, {
      id: `flight-backlog-${index}`,
      warp: `flight-${wing}`,
      placement: 'backlog',
      lastUsedAt: ago((2 + index) * 24 * 60),
      ...patch,
    }),
  );
  const warps: SampleWarp[] = [
    [STAFF, 'Staff', 5],
    ...wings.map((wing): SampleWarp => [warpOf(wing), wing.name, wing.color]),
  ];
  const built = build(
    rows,
    snapshot,
    transcripts,
    threadReads,
    FLIGHT_OPEN,
    [...staff, ...work, ...held],
    warps,
  );
  // The lab alone in the window: the sample project's own threads are left out.
  const recorded = new Set(snapshot.threads.map((thread) => thread.id));
  const threads = built.snapshot.threads.filter((thread) => !recorded.has(thread.id));
  const titled = new Map(threads.map((thread) => [thread.id, thread]));
  const through = built.rows.through;
  const asks = waits.map(({ id, ask }, index) => {
    const item = { ...askItem(id, ask, ago(3 + 4 * index)), seq: through + index + 1 };
    return { item, need: askNeed(titled.get(id)!, ask, item) };
  });
  const posted = decisions.slice(0, OPEN_DECISIONS).map((decision, index) => {
    const item = decisionItem(decision, ago(36 - 9 * index));
    return { item, need: decisionNeed(decision, item) };
  });
  const page = chiefPage(posted.map(({ item }) => item));
  // Each decision's need holds the question as the transcript does, at its place there.
  const decided = posted.map(({ item, need }) => {
    const shown = page.items.find((each) => each.id === item.id) ?? item;
    return { item: shown, need: { ...need, question: shown, since: shown.at ?? need.since } };
  });
  // A waiting thread's open item is a row, so the Inbox answers it in place,
  // and the last item of its transcript.
  const entries: Entry[] = asks.map(({ item }) => ({
    tbl: 'items',
    key: JSON.stringify([item.threadId, item.id]),
    thread: item.threadId,
    seq: item.seq,
    row: { seq: item.seq, body: item },
  }));
  const waiting = Object.fromEntries(
    asks.flatMap(({ item }) => {
      const page = built.transcripts[item.threadId];
      return page ? [[item.threadId, { ...page, items: [...page.items, item] }]] : [];
    }),
  );
  return {
    ...built,
    rows: {
      ...built.rows,
      entries: [...built.rows.entries.filter((entry) => !recorded.has(entry.key)), ...entries],
      through: through + entries.length,
    },
    snapshot: {
      ...built.snapshot,
      threads,
      needsHuman: [...asks, ...decided].map(({ need }) => need),
    },
    transcripts: {
      ...Object.fromEntries(
        Object.entries({ ...built.transcripts, ...waiting }).map(([id, each]) => [
          id,
          longer(each),
        ]),
      ),
      [FLIGHT_OPEN]: openPage(),
      [FLIGHT_CHIEF]: page,
    },
    ...quiet,
  };
}

/**
 * The lab's analytics for whatever window is asked: each warp's sampling
 * threads and tokens by bucket, a working day's shape with a wobble of each
 * warp's own, so the Analytics page has charts to draw. Worked out from the
 * request, so every window and bucket has its answer.
 */
export function flightAnalytics(
  asked: { from?: string; to?: string; bucket?: number; starts?: string[] } = {},
) {
  const bucket = asked.bucket ?? 900;
  const to = asked.to ? Date.parse(asked.to) : Date.now();
  const from = asked.from ? Date.parse(asked.from) : to - 86_400_000;
  const count = asked.starts?.length ?? Math.max(1, Math.ceil((to - from) / (bucket * 1000)));
  const at = (index: number) =>
    asked.starts?.[index] ? Date.parse(asked.starts[index]) : from + index * bucket * 1000;
  // More at work by day than by night, and never quite the same from one bucket to the next.
  const level = (index: number, seed: number) => {
    const hour = new Date(at(index)).getHours() + new Date(at(index)).getMinutes() / 60;
    const day = 0.25 + 0.75 * Math.max(0, Math.sin(((hour - 7) / 14) * Math.PI));
    return (
      day * (0.7 + 0.3 * Math.sin(index * 0.37 + seed * 1.9) + 0.15 * Math.sin(index * 1.3 + seed))
    );
  };
  const series = (seed: number, size: number) =>
    Array.from({ length: count }, (_, index) => Math.max(0, level(index, seed) * size));
  const groups = wings.flatMap((wing, nth) =>
    [false, true].map((subagent) => {
      const size = (subagent ? 0.6 : 1.6) * (1 + (nth % 4) * 0.35);
      const sampling = series(nth + (subagent ? 20 : 0), size);
      const tokens = (share: number) =>
        sampling.map((value) => Math.round(value * share * bucket * 40));
      return {
        warp: warpOf(wing),
        subagent,
        sampling,
        input: tokens(1),
        cachedInput: tokens(6),
        cacheWrite: tokens(0.5),
        output: tokens(0.3),
        searches: sampling.map((value, index) => (index % 5 === nth % 5 ? Math.round(value) : 0)),
      };
    }),
  );
  const sum = (pick: (group: (typeof groups)[number]) => boolean) =>
    Array.from({ length: count }, (_, index) =>
      Math.ceil(
        groups.filter(pick).reduce((total, group) => total + group.sampling[index], 0) * 1.25,
      ),
    );
  return {
    from: new Date(from).toISOString(),
    to: new Date(to).toISOString(),
    bucket,
    count,
    groups,
    peaks: {
      all: sum(() => true),
      topLevel: sum((group) => !group.subagent),
      subagent: sum((group) => group.subagent),
    },
    today: {
      topLevel: { tokens: 184_200_000, seconds: 312_400 },
      subagent: { tokens: 61_700_000, seconds: 98_300 },
    },
    inFlight: { topLevel: 31, subagent: 11 },
    webSearch: {
      today: { topLevel: 212, subagent: 96 },
      quota: { used: 308, limit: 2500 },
      threads: [
        {
          thread: 'flight-nan-0',
          title: 'Bisect the NaN at step 41k',
          warp: 'flight-nan',
          subagent: false,
          count: 41,
          last: new Date(to - 240_000).toISOString(),
        },
        {
          thread: 'flight-evals-0',
          title: 'Nightly eval sweep',
          warp: 'flight-evals',
          subagent: false,
          count: 27,
          last: new Date(to - 900_000).toISOString(),
        },
      ],
    },
  };
}
