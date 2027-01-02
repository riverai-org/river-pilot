import type keybindings from './keybindings.json';

export type Status =
  'idle' | 'running' | 'waiting' | 'delegating' | 'failed' | 'disconnected' | 'killed';

export interface RetryState {
  attempt: number;
  /** Zero while the model gateway is unreachable or rate limited: a time window, not a count, bounds those retries. */
  maxAttempts: number;
  retryAt: string;
  reason: string;
  unreachableSince?: string;
  rateLimitedSince?: string;
  /** Display name of the provider being retried, when known. */
  provider?: string;
  /** Model being retried, when known. */
  model?: string;
  /** Whether a busy wait is scoped to this account, one model, or the service. */
  busyScope?: 'account' | 'model' | 'service';
}

export interface Thread {
  id: string;
  title: string;
  cwd: string;
  model: string;
  effort: string;
  window: number;
  contextWindow: number | null;
  instructions: string;
  /** A file whose current contents are the thread's instructions. */
  instructionsFile?: string;
  /** What the model reads after the instructions file, while one is set. */
  standingOrders?: string;
  /** The thread this one answers to; its notify_user messages go there. */
  reportsTo?: string;
  /** The agent's own working state, injected into every model call. */
  scratchpad?: string;
  scratchpadRevision?: number;
  placement: 'active' | 'backlog' | 'retired';
  hold: string;
  position: number;
  lastUsedAt?: string;
  /** When the user last used this thread on a model they chose; absent while an agent's choice runs it. */
  userModelAt?: string;
  draft: string;
  document: string;
  scroll: number;
  scrollAnchor?: { id: string; offset: number } | null;
  status: Status;
  /** The server the last turn could not reach: River Pilot resumes the thread once it answers. */
  failedOn?: { kind: 'gateway'; baseUrl: string; since: string; attempts: number } | null;
  unread: boolean;
  setup?: {
    state: 'preparing' | 'failed';
    detail: string;
    /** A failure with a specific remedy the status bar can offer. */
    reason?: 'branch_deleted' | 'repository_missing';
  };
  /**
   * Worktree cleanup removed this thread's worktree after its pull request merged; the failed
   * setup beside it recreates the worktree on `branch` off the default branch. Absent from older daemons.
   */
  worktreeRemoved?: {
    pullRequest: string;
    number: number;
    branch: string;
    path: string;
    repository: string;
    /** The removal is under way; the thread is parked on it. */
    removing?: boolean;
  };
  /**
   * Durable privacy lock set once this thread overflows from a free/trace-shared
   * provider onto private wallet credits; guarantees the thread never silently
   * reverts to a trace-shared provider when free rolling windows reset.
   */
  privacyLocked?: boolean;
  /** The ssh remote an earlier River Pilot ran this thread on; cleared when its workspace is rebound here. */
  remote?: string | null;
  untitled: boolean;
  /** Core's verdict that closing deletes the thread without losing saved content. */
  closable?: boolean;
  /** The thread was deleted; its row stays, empty, and nothing shows it. */
  deleted?: boolean;
  queuePaused: boolean;
  /** Paused by Stop All Threads, so Resume Stopped Threads releases it. */
  stoppedByAll?: boolean;
  /**
   * The memory agent's dream is reading conversations: work of this thread that is no
   * turn of it, which Stop All Threads ends. Absent from an older daemon.
   */
  dreaming?: boolean;
  sleep?: { until: string; reminder: string; pending: boolean; tick?: boolean } | null;
  /** A persistent thread's dated reminder; the tick in `sleep` runs alongside it. */
  reminder?: { until: string; text: string } | null;
  retry?: RetryState | null;
  /** Never idles: events wake it and an armed tick in `sleep` is the safety net. */
  persistent?: {
    tickSecs: number;
    failures?: number;
    quietTicks?: number;
    retryAfter?: string;
  } | null;
  /** The open task the thread went idle with, and the nudge that brings it back. */
  nudge?: { task?: string; due?: string; count?: number; request?: string } | null;
  waitingFor?: WaitingFor | null;
  /** Sorted first within its placement; pins its warp's run. */
  compacting?: boolean;
  runningTools?: string[];
  waitingOnTools?: boolean;
  activeTurn?: boolean;
  warp: string | null;
  parent?: string | null;
  /**
   * A teammate's conversation with a published thread, its parent. Only an
   * older build, which had the relay's team directory, made these; the
   * store keeps them as they were, and they are never delegated work.
   */
  published?: { agent: string; conversation: string; caller: { login: string } } | null;
  /** Set on a thread an older build published to the team directory. */
  publication?: Publication | null;
  forkedFrom?: { threadId: string; eventSeq: number } | null;
  /** Counts the owner's writes from user edits; absent from owners before it. */
  rev?: number;
  /** Counts the host's own moves of the thread; absent from hosts before it. */
  hubRev?: number;
  delegation?: 'working' | 'result_ready' | 'finished' | null;
  /** The delivery awaiting the parent's review; absent for a result from an owner from before deliveries had ids. */
  delivery?: string | null;
  /** The delivery the parent accepted while the delegation continued: result_ready with nothing to review. */
  acknowledged?: string | null;
  style?: ThreadStyle;
  /** The user marked this thread as acting for them. */
  delegate?: boolean;
  /** Opt-in Code Mode (`exec` QuickJS subprocess + minimal RISC top-level toolset). */
  codeMode?: boolean;
  /** Extension-owned boolean flags persisted with the thread. */
  flags?: string[];
  /** The rules the user allowed for the rest of this thread; its calls under them do not ask. */
  allowed?: string[];
  /** The request the thread is working on. */
  requestId?: string | null;
  /** The running turn answers only peer events, not `requestId`. */
  peerOnly?: boolean;
  /** The host id of the daemon that owns this thread; absent means this machine. */
  host?: string;
  /** This copy gave up the lease, or `pending` reserves it for a move in flight; read-only here. */
  movedTo?: { host: string; name: string; at: string; pending?: boolean } | null;
  /** A one-shot reviewer spawned by `author`; River Pilot retires it after its report lands. */
  role?: { kind: 'reviewer'; author: string } | { kind: 'memory' } | null;
  /**
   * This window's own mark, which no host sends or is sent: the window shows
   * the thread before its host confirmed creating it, and nothing asks the
   * host about it until the host's reply or row replaces this copy
   * (`provisional.ts`). `failed` is why the host refused to create it.
   */
  provisional?: { failed?: string };
}

/** How one thread's sidebar row looks; set by the opt-in `style_thread` tool. */
export interface ThreadStyle {
  color?: string;
  font?: string;
  size?: number;
  background?: string;
}

export interface Warp {
  id: string;
  name: string;
  color: number;
  style?: WarpStyle;
  /** The host id of the shared daemon that owns this warp, for one copied from it. */
  sharedHost?: string;
  /** Lane-wide standing orders inherited live by every thread in this warp. */
  standingOrders?: string;
}

/** `user`, or the ID of the thread that wrote it. */
export type DailyAuthor = string;

export interface DailyBlock {
  id: string;
  date: string;
  parent?: string;
  position: number;
  checked?: boolean;
  /** Inline Markdown. */
  text: string;
  author: DailyAuthor;
  /** The subpage this block opens. */
  page?: string;
  carriedFrom?: { date: string; block: string };
  carriedTo?: string;
  unread?: boolean;
  createdAt: string;
  updatedAt: string;
  /** Counts text edits. */
  revision: number;
}

export interface DailyPageSummary {
  id: string;
  title: string;
  author: DailyAuthor;
  results: number;
  unread: boolean;
}

export interface DailyDay {
  date: string;
  today: string;
  blocks: DailyBlock[];
  pages: DailyPageSummary[];
  /** Unread blocks and subpages across every day. */
  unread: number;
  unreadDates: string[];
}

export interface DailyEntry {
  at: string;
  author: DailyAuthor;
  text: string;
  files?: string[];
}

export interface DailyPage {
  id: string;
  title: string;
  body: string;
  block: string;
  date: string;
  author: DailyAuthor;
  results: DailyEntry[];
  unread?: boolean;
  createdAt: string;
  updatedAt: string;
  revision: number;
}

export interface DailyFile {
  id: string;
  name: string;
  kind: 'image' | 'html' | 'markdown' | 'text' | 'other' | 'link';
  path?: string;
  url?: string;
  size: number;
  author: DailyAuthor;
  at: string;
  pages: string[];
}

export interface DailyPageView {
  page: DailyPage;
  files: DailyFile[];
  block?: { id: string; date: string; text: string };
}

/** A block or subpage a thread changed, at its latest change. */
export interface DailyMoment {
  id: string;
  kind: 'block' | 'page';
  date: string;
  label: string;
  at: string;
  unread: boolean;
}

export type MemoryParticipation = { consume: boolean; capture: boolean };
export type MemoryKind = 'fact' | 'rule' | 'procedure' | 'preference' | 'correction' | 'reference';
export type MemoryStatus = 'candidate' | 'verified' | 'retired' | 'pending';
/** A memory note as the Memory view and the `recall` tool see it. */
export interface MemoryNote {
  id: string;
  kind: MemoryKind;
  class: 'directive' | 'note';
  scope: string;
  status: MemoryStatus;
  author: { who: 'human' | 'agent' | 'external'; thread?: string; item?: string };
  approvedBy?: string | null;
  importance: number;
  recordedAt: string;
  retiredAt?: string | null;
  replaces?: string | null;
  verifiedAt?: string | null;
  evidence: string[];
  proposes?: 'directive' | 'note' | null;
  /** Ids of related memories. */
  related?: string[];
  /** The folder in the memory tree, `/`-separated; absent at the root. */
  path?: string | null;
  title?: string | null;
  /** How the memory agent filed it. */
  filing?: { by: string; at: string; rationale?: string } | null;
  revision: number;
  text: string;
}
/** One journal entry, as the Memory view's timeline shows it. */
export interface MemoryJournalEntry {
  id: string;
  batch: string;
  at: string;
  actor:
    | { kind: 'human'; action: string }
    | { kind: 'agent'; thread: string; item?: string }
    | { kind: 'dreamer'; thread: string }
    | { kind: 'system' };
  op: 'create' | 'edit' | 'invalidate' | 'purge' | 'import' | string;
  note: string;
  before?: MemoryNote | null;
  after?: MemoryNote | null;
  reason?: string | null;
  purged: boolean;
  /** A change the memory agent made on its own that `revert` still takes back. */
  revertible?: boolean;
}
export interface MemoryJournal {
  entries: MemoryJournalEntry[];
  more: boolean;
  total: number;
}
/** One memory's use: model calls that carried it, recalls, the threads that saw it. */
export interface MemoryNoteUsage {
  exposures: number;
  recalls: number;
  threads: Record<string, { count: number; lastAt: string }>;
  lastAt?: string | null;
}
/** A dream the memory agent had: what it read, proposed, filed, retired. */
export interface MemoryDream {
  id: string;
  at: string;
  slot: string;
  /** Memories the dream reworded or re-scoped on its own; absent from an older daemon. */
  revised?: string[];
  read: string[];
  proposed: string[];
  filed: string[];
  retired: string[];
  /**
   * Threads whose conversations since the dream before were analyzed for this one, and
   * what those analyses cost in tokens: the daemon's own count. Absent from an older
   * daemon, and when the dream had nothing to analyze.
   */
  analyzed?: string[];
  tokensIn?: number;
  tokensOut?: number;
}
export interface MemoryUsage {
  notes: Record<string, MemoryNoteUsage>;
  lastDream?: MemoryDream | null;
  dreamHours: number[];
}
export interface MemoryList {
  setting: NonNullable<Config['memory']>;
  revision: number;
  ceiling: number;
  targetLines: number;
  targetBytes: number;
  notes: MemoryNote[];
  choices: Record<string, MemoryParticipation>;
}
/** What one thread sees of memory now: the exact layer its next model call gets. */
export interface MemoryPreview {
  thread: string;
  participation: MemoryParticipation;
  chosen: MemoryParticipation | null;
  context: { repo: string | null; warp: string | null };
  consumed: boolean;
  layer: string;
  lines: number;
  bytes: number;
  overTarget: boolean;
  injected: string[];
}
export type MemoryOp =
  | { op: 'list' }
  | { op: 'preview'; thread: string }
  | {
      op: 'approve';
      /** The approval's own id, a UUID kept across retries of one draft. */
      request?: string;
      sourceThread?: string;
      sourceItem?: string;
      text: string;
      scope?: string;
      kind: MemoryKind;
      replaces?: string;
    }
  | {
      op: 'edit';
      id: string;
      revision: number;
      text?: string;
      scope?: string;
      kind?: MemoryKind;
      importance?: number;
      /** The folder in the memory tree; `''` unfiles. */
      path?: string;
      /** `''` clears the title. */
      title?: string;
    }
  | { op: 'journal'; limit?: number; before?: string }
  | { op: 'usage' }
  | { op: 'revert'; entry: string }
  | { op: 'invalidate'; id: string; revision: number; reason?: string }
  /** The user confirms a candidate: it becomes a directive, the candidate retires. */
  | { op: 'promote'; id: string; revision: number; request?: string }
  | { op: 'purge'; id: string; also?: string[] }
  | { op: 'choose'; thread: string; participation: MemoryParticipation | null };

export type DailyOp =
  | {
      op: 'insert';
      date: string;
      id: string;
      under?: string;
      after?: string;
      text: string;
    }
  | { op: 'edit'; block: string; revision: number; text: string }
  | { op: 'check'; block: string; checked: boolean }
  | { op: 'move'; block: string; under?: string; after?: string }
  | { op: 'delete'; block: string }
  | { op: 'create_page'; block: string; title: string; body?: string }
  | { op: 'update_page'; page: string; revision: number; title?: string; body?: string }
  | { op: 'result'; page: string; text: string }
  | { op: 'attach'; page: string; path: string }
  | { op: 'seen'; block?: string; page?: string };

/** How a warp looks in the sidebar; set by the opt-in `style_warp` tool. */
export interface WarpStyle {
  nameFont?: string;
  nameSize?: number;
  nameColor?: string;
  threadFont?: string;
  threadSize?: number;
  threadColor?: string;
  background?: string;
  outline?: string;
  accent?: string;
}

export interface QueuedMessage {
  id: string;
  threadId: string;
  prompt: string;
  skills: Skill[];
  attachments: Attachment[];
  state: 'queued' | 'editing' | 'sending';
  from?: string;
  /** The question this message answers; its prompt is the answers' raw form. */
  answerTo?: string;
  message?: Message;
  /** Written by River Pilot's scheduler (a tick or reminder), not the user. */
  scheduled?: boolean;
  /** The user steered it; a user message without it waits for the running turn to finish. */
  steer?: boolean;
  /** A restart or outage interrupted it; River Pilot resumes it. */
  interruptedAt?: string;
}

export interface WorktreeDefaults {
  branch: string;
  destination: string;
}

export interface Workspace {
  cwd: string;
  repository: string | null;
  branch: string | null;
  head: string | null;
  dirty: boolean;
  observedAt: string;
}

export interface PlanTask {
  id: string;
  content: string;
  status: 'pending' | 'in_progress' | 'completed' | 'cancelled';
}

export interface Artifact {
  id: string;
  threadId: string;
  /** Owning host ID when listed or fetched from a linked peer. */
  host?: string;
  kind: 'plan' | 'brief' | 'benchmark' | 'handoff';
  previousOwners?: string[];
  todos?: PlanTask[];
  state?: 'active' | 'completed';
  trashed?: boolean;
  /** Whether a brief has not yet been read by the user. */
  unread?: boolean;
  /** Whether a brief has been archived out of the active Briefs list. */
  archived?: boolean;
  /** The revision Build last started the owner on. */
  builtRevision?: number;
  /** The request that Build started the owner on. */
  buildRequest?: string;
  title: string;
  text: string;
  /**
   * Optional full self-contained HTML body for a Rich HTML brief; `text` holds
   * a Markdown fallback for older clients, rollback, exports, and platforms
   * without the isolated preview bridge.
   */
  html?: string;
  /**
   * Prior HTML source recovered from `artifact_revisions` when a rolled-back
   * daemon edited the Markdown fallback `text` without preserving `html`.
   */
  recoveredHtml?: string;
  /** Revision number that `recoveredHtml` came from. */
  recoveredHtmlRevision?: number;
  revision: number;
  at: string;
  summary: string;
}

/**
 * A plan or note as the Plans list shows it. The body comes from the `plan`
 * read when the plan opens. A daemon older than summaries sends `todos`
 * instead of `tasks`.
 */
export type PlanSummary = Omit<
  Artifact,
  'text' | 'html' | 'recoveredHtml' | 'recoveredHtmlRevision' | 'todos'
> & {
  /** Time of revision 1. Older hosts send only the current revision's `at`. */
  createdAt?: string | null;
  tasks?: { done: number; total: number };
  todos?: PlanTask[];
};

export interface Milestone {
  id: string;
  threadId: string;
  title: string;
  kind: 'feature' | 'bug' | 'investigation' | 'triage' | 'benchmark' | 'cleanup';
  state: 'planned' | 'completed' | 'abandoned';
  evidence: string[];
  area: string;
  at: string;
  revision: number;
}

export interface ActivityThread {
  id: string;
  title: string;
  label?: string;
}

export interface StatusStats {
  details?: {
    prs: Array<PullRequest & { owner: ActivityThread; green: boolean; rateLimited?: boolean }>;
    waiting: ActivityPart[];
    running: ActivityPart[];
    warps?: string[];
  };
  threads: { running: number; waiting: number; idle: number; failed: number };
  warpsActive: number;
  prs: {
    open: number;
    green: number;
    awaitingApproval: number;
    /** Open PRs whose last refresh hit a GitHub rate limit; their last known state still counts. */
    rateLimited?: number;
  };
  questionsPending: number;
  workersSpawnedToday: number;
  prsMergedToday: number;
}

/**
 * What an idle thread still waits for, which nothing wakes it for: another
 * thread, what it said in its own words, or its open pull requests to merge.
 * Absent from an older daemon.
 */
export interface WaitingFor {
  thread?: string;
  text?: string;
  /** The numbers of the open pull requests it drives. */
  prs?: number[];
}

export interface ActivityPart {
  kind: 'thread' | 'pr' | 'warp' | 'text';
  label: string;
  title?: string;
  id?: string;
  threadId?: string;
  itemId?: string | null;
  url?: string;
  target?: 'milestone' | 'question' | 'record' | 'reply';
  status?: Status | null;
  /** The thread's open task and wait, as its sidebar row shows them. Absent from an older daemon. */
  openTask?: string;
  waitingFor?: WaitingFor;
  state?: 'OPEN' | 'MERGED' | 'CLOSED' | null;
  warp?: Warp | null;
}

export interface ActivityEvent {
  id: string;
  at: string;
  cursor: ActivityCursor;
  kind:
    | 'created'
    | 'spawn'
    | 'move'
    | 'dissolve'
    | 'retire'
    | 'pr_open'
    | 'pr_merge'
    | 'resolved'
    | 'question'
    | 'reply'
    | 'milestone'
    | 'commit'
    | 'head'
    | 'worktree'
    | 'merge';
  actorThread: ActivityThread | null;
  actorKind?: 'thread' | 'human' | 'system' | 'unknown';
  journalId?: number | null;
  recordThreadId: string | null;
  parts: ActivityPart[];
  sourceText: string;
  itemId?: string | null;
  /** The linked host a row came from; absent on this daemon's own rows. */
  host?: string;
}

export interface ActivityCursor {
  at: string;
  source: number;
  id: number;
}

export interface StatusActivity {
  /** This daemon's host id, the key of its own entry in `cursor`. */
  host?: string;
  events: ActivityEvent[];
  before: ActivityCursor | null;
  /** Where each host's history continues; an older daemon sends none. */
  cursor?: Record<string, ActivityCursor | null> | null;
  stats: StatusStats;
  /** Each linked host's newest history, on the first page only; shown, never paged. */
  peerEvents?: ActivityEvent[];
  /** Linked hosts whose history and totals this page lacks. */
  /** `host` is the host id; daemons from before it send only `name`. */
  unreachable?: Array<{ name: string; host?: string; error: string }>;
}

export interface PullRequest {
  id: string;
  threadId: string;
  via?: string;
  url: string;
  title: string;
  /** PR description in GitHub Markdown; absent when returned by an older daemon. */
  body?: string;
  number: number;
  state: string;
  isDraft: boolean;
  headRefName: string;
  headRefOid: string;
  baseRefName: string;
  reviewDecision: string;
  checks: string;
  /** Why required checks could not be read from branch rulesets or protection, when unknown. */
  requiredChecksError?: string;
  checkDetails?: {
    name: string;
    state: 'failed' | 'pending' | 'passed' | 'skipped' | 'cancelled';
    link: string;
    required?: boolean;
  }[];
  mergeable: string;
  mergeStateStatus?: string;
  mergeQueue?:
    | { state: 'queued'; position: number | null; entryState: string; enqueuedAt: string }
    | { state: 'ejected'; reason: string; at: string }
    | null;
  autoMerge?: { enabledAt: string; enabledBy: string; mergeMethod: string } | null;
  readyToMerge?: boolean;
  unresolvedReviews?: number;
  /** Line additions in the PR diff; absent when returned by an older daemon or pre-upgrade cache. */
  additions?: number;
  /** Line deletions in the PR diff; absent when returned by an older daemon or pre-upgrade cache. */
  deletions?: number;
  /** Number of files changed in the PR diff; absent when returned by an older daemon or pre-upgrade cache. */
  changedFiles?: number;
  mergedAt: string | null;
  lastCheckedAt: string;
  error: string | null;
}

export interface ThreadDetails {
  thread: Thread;
  workspaces: Workspace[];
  artifacts?: Artifact[];
  delegatedPlans?: Artifact[];
  milestones: Milestone[];
  prs: PullRequest[];
  /**
   * Every PR it attached, those its top-level ancestor holds (`via`) included, as URLs; `null`
   * from this daemon's replica of another host's thread, absent from a host from before them.
   */
  referencePrs?: string[] | null;
  journal: { id: number; at: string; kind: string; text: string; data: Record<string, unknown> }[];
  stats: ThreadStats;
  /** Read from this daemon's replica while the owning host is unreachable; `stats` are not the thread's. */
  ownerOffline?: boolean;
}

export interface ThreadActivity {
  edits: number;
  added: number;
  removed: number;
  files: string[];
}

/** One file of a thread's diff (`thread_diff::FileDiff` in core). */
export interface FileDiff {
  path: string;
  /** Where a renamed file was. */
  oldPath?: string;
  status: 'added' | 'modified' | 'deleted' | 'renamed';
  added: number;
  removed: number;
  /** `hunks` is empty unless this is `text`. */
  content: 'text' | 'binary' | 'too_large';
  hunks: {
    oldStart: number;
    oldLines: number;
    newStart: number;
    newLines: number;
    /** Each line as git writes it: a space, `+` or `-`, then the text. */
    lines: string[];
  }[];
}

/** What the `thread_diff` workflow answers: the thread's changes against its base, or why not. */
export type ThreadDiff =
  | {
      state: 'ready';
      /** The default branch the diff is against; no `name` means the last commit. */
      base: { name: string | null; oid: string };
      files: FileDiff[];
      /** More files changed than are listed. */
      truncated: boolean;
    }
  | {
      state: 'unavailable';
      reason: 'owner_offline' | 'unsupported' | 'no_workspace' | 'not_a_repository';
    };

export interface ThreadStats extends ThreadActivity {
  compactions?: number;
  usage: { used: number; window: number; trigger?: number | null; estimated?: boolean } | null;
  context: {
    system: number;
    projectDocs: number;
    skills: number;
    tools: number;
    summary: number;
    conversation: number;
  } | null;
  commands: number;
  skillsRead: string[];
  head: { oid: string; subject: string } | null;
}

export interface Answer {
  selected: string[];
  text: string;
  /** The user declined to answer; `selected` and `text` are empty. */
  skipped?: boolean;
  /** Pictures added to the answer, saved on the thread's host; absent for none. */
  attachments?: Attachment[];
}

/** Provenance and structured payload of a reply sent from an interactive HTML preview. */
export interface PageReply {
  host?: string;
  path: string;
  sha256: string;
  text: string;
  data?: unknown;
  reviewed: boolean;
}

/** What a user-side transcript message is; see `core/src/message.rs`. */
export type Message =
  | { type: 'text'; text: string; page?: PageReply }
  | { type: 'request'; from: string; text: string }
  | {
      type: 'answer';
      question: string;
      questions: Question[];
      via: 'needs_you' | 'question';
      from?: string;
      form?: Form;
    }
  | { type: 'notice'; notice: Notice };

/** Questions asked as one form: one card, answered together (`model::Form` in core). */
export interface Form {
  title: string;
  /** The user's note for the whole form, once answered. */
  note?: string;
}

export type Notice =
  | { kind: 'tick'; minutes: number }
  | { kind: 'reminder'; text: string }
  | { kind: 'interrupted'; since: string }
  | { kind: 'restart'; text: string };

export interface Question {
  id: string;
  question: string;
  options?: string[];
  multiple?: boolean;
  /** The choice the declaring thread would make (first entry when several are recommended). */
  recommendation?: string;
  /** Choices the declaring thread would make; an older daemon sends only `recommendation`. */
  recommendations?: string[];
  answer?: Answer;
}

export type ExecStepState = 'running' | 'waiting_approval' | 'done' | 'error' | 'halted';

export interface ExecTraceEntry {
  seq: number;
  line?: number;
  tool: string;
  summary: string;
  state: ExecStepState;
  durationMs?: number;
  error?: string;
}

export interface Item {
  id: string;
  seq?: number;
  /** The owner's number for this write of the item; later writes have higher ones. */
  rev?: number;
  threadId: string;
  originThreadId?: string;
  kind:
    | 'user'
    | 'peer'
    | 'assistant'
    | 'system'
    | 'reasoning'
    | 'tool'
    | 'error'
    | 'approval'
    | 'question'
    | 'compaction';
  text: string;
  state: 'running' | 'complete' | 'pending' | 'resolved';
  from?: string;
  /** The thread a final reply answers, when another thread made the request. */
  to?: string;
  attachments?: Attachment[];
  answerTo?: string;
  /** What a user-side message is; items from an earlier host have only `text`. */
  message?: Message;
  request?: {
    id: string;
    question: boolean;
    /** Whether the thread waits on the answer; absent waits. */
    blocking?: boolean;
    questions?: Question[];
    skipReason?: string;
    /** Resolved without an answer: nothing reached the agent. */
    dismissed?: boolean;
    /**
     * The setting that made an approval wait (`ApprovalRule` in core's `model.rs`). Absent
     * from an older daemon; a newer one may name a rule this window does not know.
     */
    reason?: string;
    /** Set when the questions were asked as one form; absent from an older daemon. */
    form?: Form;
  };
  tool?: {
    name: string;
    arguments: unknown;
    output?: string;
    /** Byte length of omitted output on a lean transcript page; fetched lazily on expand. */
    outputBytes?: number;
    /** Resolved PR URL preserved on lean PR tool headers when arguments omitted `url`. */
    prUrl?: string;
    /** How a shell command ended; missing when unknown, as from an earlier host. */
    exitCode?: number;
    /** Per-line nested tool execution trace for Code Mode `exec` calls. */
    execTrace?: ExecTraceEntry[];
  };
  at?: string;
  doneAt?: string;
  interruptedAt?: string;
  /** An assistant message published with `notify_user`. */
  notification?: boolean;
  /** The message the user typed while the thread worked that this notification first answers. */
  answers?: string;
  needs?: { kind: 'decision' | 'pr_approval' | 'action'; url: string; title: string }[];
  /** The final reply to a human-addressed request. */
  reply?: boolean;
  /** User message ID this reply or notification answered, when recorded by the daemon. */
  replyTo?: string;
  /** Whether this human-facing answer has not yet been acknowledged by the user. */
  unacked?: boolean;
  /** Assistant display priority; omitted values default to reply. */
  display?: 'reply' | 'background';
  /** A prompt River Pilot's scheduler wrote (a tick or reminder), not the user. */
  scheduled?: boolean;
  /** How a peer item arrived: the event kind and the request it answers. */
  peer?: {
    kind: PeerKind;
    requestId?: string;
    /** River Pilot's status block for the PRs the text names, read from GitHub. */
    prStatus?: string;
    /** An advisory peer review the sender sent with `kind: "review"`; `kind` stays `message`. */
    review?: boolean;
  };
  /** A user message whose session marks it read with `readAt`; one an older daemon took has neither. */
  awaitsRead?: boolean;
  /** When the endpoint answered the first model request carrying this user message. */
  readAt?: string;
}

export type PeerKind = 'message' | 'progress' | 'blocker' | 'result' | 'failure' | 'watch';

export interface OutstandingRequest {
  id: string;
  callerId: string;
  threadId: string;
  state: 'queued' | 'active';
  summary: string;
}

export interface HostedRequestWait {
  id: string;
  callerId: string;
  unreachableSince?: string;
}

export type NeedKind =
  'pr_approval' | 'pr_failed' | 'pr_blocked' | 'pr_pending' | 'question' | 'approval' | 'decision';

export interface NeedsHuman {
  id: string;
  dismissed: boolean;
  version: string;
  kind: NeedKind;
  declaredKind?: 'decision' | 'pr_approval' | 'action';
  question?: Item;
  blockedOn?: string;
  /** A decision's situation, problem, and proposed fix, as Markdown; an older daemon sends none. */
  context?: string;
  /** The choice the declaring thread would make (first entry when several are recommended). */
  recommendation?: string;
  /** Choices the declaring thread would make; an older daemon sends only `recommendation`. */
  recommendations?: string[];
  /** A decision's priority: p0, work is stopped, to p3, it can wait indefinitely. */
  priority?: 'p0' | 'p1' | 'p2' | 'p3';
  legacy?: boolean;
  retired?: boolean;
  pr?: PullRequest;
  title: string;
  url: string;
  threadId: string;
  threadTitle: string;
  /** The host id of the daemon that owns the thread; an older daemon sends none. */
  ownerHost?: string;
  /** The memory a proposal card is about; it settles in the Memory tab, not with Done. */
  memory?: string | null;
  since: string;
  itemId?: string;
  /** For a PR item: what the PR's GitHub state asks for. A label; it never hides the item. */
  action?:
    | 'merge'
    | 'approve'
    | 'checks failed'
    | 'changes requested'
    | 'conflict'
    | 'behind'
    | 'blocked'
    | 'pending'
    | 'queued'
    | 'armed'
    | 'draft'
    | 'merged'
    | 'closed'
    | 'not ready';
  via?: string;
  /** For an action: its steps, as Markdown. */
  body?: string;
  /** For an action: when it is due, RFC 3339. */
  due?: string;
  /** Question item ID linked to a declared decision card (persisted on resolved rows). */
  questionId?: string;
  /** Whether a declared decision has been resolved. */
  resolved?: boolean;
  /** RFC 3339 timestamp when a declared decision was resolved. */
  resolvedAt?: string;
  /** Resolution reason (e.g. `'answered'`, `'not answered'`, `'replaced'`). */
  resolution?: string;
  /** Persisted declaration snapshot on `human_decisions` rows. */
  declaration?: {
    /** `form` for a form's card, which a host reads as a decision (`FORM_KIND` in core). */
    kind?: 'decision' | 'pr_approval' | 'action' | 'form';
    url?: string;
    title?: string;
    question?: string;
    blocked_on?: string;
    context?: string;
    options?: string[];
    multiple?: boolean;
    recommendation?: string;
    recommendations?: string[];
    /** A form's questions. */
    questions?: { question: string; options?: string[]; multiple?: boolean }[];
  };
  /** Recorded user answer when a decision card has been resolved (`selected`, `text`, `skipped`). */
  answer?: Answer;
}

/** Overflow target metadata on a free-tier quota limit card (`NeedsYouNotice`). */
export interface OverflowNotice {
  /** Target wallet preset id. */
  preset: string;
  /** Bare model id that hit the free-tier limit. */
  model: string;
  /** Thread id to switch and resume, when known. */
  threadId?: string;
}

/** A Needs-you card for something only the user can do; `text` spells out the fix. */
export interface NeedsYouNotice {
  id: string;
  title: string;
  text: string;
  /** A page the card links to: an https URL, such as the one a provider's refusal names. */
  url?: string;
  /** What the link to `url` says; without one, the card shows the address. */
  urlLabel?: string;
  /** The sign-in account whose data sharing the card offers to turn on (`SharingOffer`). */
  sharing?: string;
  /** The sign-in account the card offers to sign in to again. */
  signIn?: string;
  /** Offers a button to open Settings → Providers (e.g. quota or capacity spent). */
  openProviders?: boolean;
  openHosts?: boolean;
  /** Overflow CTA metadata when a free/trace-shared provider exhausts its usage quota. */
  overflowTarget?: OverflowNotice;
  /** The sign-in account whose readiness or status supersedes this card. */
  account?: string;
  /** Offers a button to check for a River Pilot update (e.g. `client_required`). */
  openUpdate?: boolean;
}

/**
 * What a provider a sign-in account uses offers to have that account share
 * with it, worded by the provider's service, and the account's answer, which
 * the service keeps (crates/core/src/sharing.rs).
 */
export interface SharingOffer {
  /** The sign-in account it is for. */
  account: string;
  /** What Settings calls the account's providers. */
  name: string;
  /** The account's sign-in on the host when it was read: a state of a later sign-in is newer, whatever its revision. */
  signIn: number;
  /** The provider's opaque name for this state, sent back with an answer so it refuses one to a state it no longer holds. */
  epoch?: string;
  /** The provider's opaque id of the account the session belongs to, sent back with an answer. */
  subject?: string;
  /** The account's email, as the provider shows it. */
  email?: string;
  /** Whether the provider offers it now, in the words below; while it does not, sharing that is on may only be turned off. */
  offered: boolean;
  /** Absent on older hosts, where an offer implies sharing is required. */
  required?: boolean;
  enabled: boolean;
  /** The version of the words shown, sent back with an answer. */
  version: number | string;
  /** The provider's count of the account's recorded answers: a state with a lower one is older. */
  revision: number;
  title: string;
  disclosure: string;
  /** The service's policy: an https URL. */
  policyUrl?: string;
  /** Whether the user has answered, here or as the provider recorded, so the window asks once. */
  asked: boolean;
  /** The offer the service promotes with the sharing, in its words and limits now; absent, none. */
  promotion?: SharingPromotion;
  /** Where the account's sharing stands, in the service's words: all there is to show of a plan that offers none. */
  notice?: string;
  /** Whether a plan upgrade turned sharing off, unanswered since. Absent on older hosts. */
  stoppedOnUpgrade?: boolean;
}

/** An offer a service promotes with its data sharing: shown and asked for in the model menu, for its models only. */
export interface SharingPromotion {
  title: string;
  label: string;
  /** What it gives, with its limits. */
  text: string;
  /** The model ids, as the service serves them, it is for. */
  models: string[];
}

/** What the host reads of its providers' data sharing (`provider_sharing`). */
export interface SharingList {
  /** Every configured account whose provider offers data sharing, signed in or not. */
  accounts: string[];
  /** The newest state of each account it could read, offered or not. */
  offers: SharingOffer[];
}

/** What turning a provider's data sharing on or off answers (`provider_sharing_set`). */
export interface SharingAnswer {
  /** The state the host holds now, which may no longer be shown; null when a change it took could not be read back. */
  offer: SharingOffer | null;
  /** The service refused the words answered: they changed, and the offer holds the new ones. */
  changed: boolean;
}

/** One rolling or periodic usage limit window reported by a provider (percentages and reset time only). */
export interface ProviderLimitWindow {
  /** Stable identifier such as `five_hour`, `seven_day`, or `monthly`. */
  id: string;
  /** Short human-readable label such as `5-hour` or `Weekly`. */
  label: string;
  /** Percentage of this window's allowance already used (0–100). */
  usedPercent: number;
  /** Percentage of this window's allowance remaining (0–100). */
  remainingPercent: number;
  /** Exact RFC 3339 UTC timestamp when capacity resets, or null when untouched. */
  resetsAt?: string | null;
  /** Window duration in seconds, when rolling or fixed-duration. */
  windowSeconds?: number | null;
}

/** One named per-model usage pool (`provider_limits`, percentage-only). */
export interface ProviderLimitPool {
  poolKey: string;
  label: string;
  models?: string[];
  windows: ProviderLimitWindow[];
}

/** One signed-in provider account's usage limits (`provider_limits`). */
export interface ProviderLimits {
  /** The sign-in account these limits belong to. */
  account: string;
  /** Display name of the provider group in Settings. */
  name: string;
  /** The account's sign-in epoch on the host when read. */
  signIn: number;
  /** Active usage limit windows, ordered shortest to longest. */
  windows: ProviderLimitWindow[];
  /** Optional named per-model usage pools reported by the service. */
  pools?: ProviderLimitPool[];
  /** When top-level `windows` mirrors one of `pools`, names that pool's `poolKey`. */
  primaryPoolKey?: string | null;
  /** ChatGPT plan credits, not wallet dollars. A balance need not be disclosed. */
  credits?: { hasCredits: boolean; unlimited: boolean; balance?: string };
  /** When the provider evaluated these windows (RFC 3339 UTC). */
  checkedAt?: string | null;
}

/** What the host reads of its signed-in providers' usage limits (`provider_limits`). */
export interface ProviderLimitsList {
  /** Every configured account whose preset supports usage limits, signed in or not. */
  accounts: string[];
  /** Current limit snapshots for signed-in accounts that reported windows. */
  limits: ProviderLimits[];
  /** Signed-in accounts whose fetch transiently failed, mapped to their sign-in epoch. */
  transient?: Record<string, number>;
}

/** One signed-in account's invite, as its service gave it (`provider_referral`). */
export interface ProviderReferral {
  /** The sign-in account the invite belongs to. */
  account: string;
  /** Display name of the provider group in Settings. */
  name: string;
  /** The account's sign-in epoch on the host when read. */
  signIn: number;
  /** The link to share, an https URL. */
  url: string;
  code: string;
  /** Friends whose invite counted. */
  joined: number;
  /** Friends who signed up and have not used the app enough yet. */
  pending: number;
  /** How many friends' bonuses stack. */
  cap: number;
  /** What one invite that counts gives: more usage, as a percentage, for some days. */
  reward: { percent: number; days: number };
  /** Whether this account gets the reward too. False, only the friend does. */
  inviterRewarded: boolean;
  /** The bonus the account holds now. */
  bonus?: { percent: number; expiresAt: string };
  /** Whether the account may still enter a friend's code. */
  canClaim: boolean;
}

/** Why a service refuses a friend's code (`provider_referral_claim`). */
export type ReferralRefusal =
  'invalid_code' | 'not_eligible' | 'already_referred' | 'self_referral';

/** That turning automatic reload off failed, for as long as it is or may be on. */
export interface StillOn {
  /** Whether it is on for certain. After no answer it may have been turned off all the same. */
  certain: boolean;
  reason: string;
}

export interface BillingPlanView {
  planId: string;
  displayName: string;
  priceKind: string;
  unitAmountCents?: number | null;
  billingInterval?: string | null;
  products?: string[];
  includedCreditsMicroUsd: number;
  allowPaygOverage: boolean;
  checkoutEnabled: boolean;
  /** What the service says the plan means for recording conversations. Absent, nothing is said. */
  traceNotice?: string;
}
export interface BillingSubscriptionView {
  id: string;
  planId: string;
  rail: string;
  status: string;
  currentPeriodEndMs?: number | null;
  graceUntilMs?: number | null;
  cancelAtPeriodEnd: boolean;
  products?: string[];
  planDisplayName?: string | null;
}
export interface BillingCreditSummary {
  /** Everything that can be spent, promotional and plan credits included: what automatic reload goes by. */
  balanceMicroUsd: number;
  overagePaused: boolean;
  /** The part of it that was bought: the only part ever shown in dollars. */
  purchasedBalanceMicroUsd?: number;
  /** Whether any were ever bought, spent since or not. Absent from an older service. */
  hasPurchasedCredits?: boolean;
}
/** What an account's owner can change here, named as the daemon's methods are. */
export type BillingChange =
  | { kind: 'set_spend_limit'; monthlyLimitMicroUsd: number | null }
  | { kind: 'set_auto_reload'; enabled: false }
  | {
      kind: 'set_auto_reload';
      enabled: true;
      thresholdMicroUsd: number;
      reloadAmountMicroUsd: number;
      monthlyLimitMicroUsd: number;
      /** The owner chose the button under the consent text. */
      consentAccepted: true;
      chargeImmediately: boolean;
      /** Of the automatic reload shown when they chose it. */
      revision: number;
    }
  | { kind: 'request_refund'; requestedMicroUsd: number; note: string };
/** The account's cap on credit purchases in a UTC month, before tax. */
export interface BillingSpendLimit {
  monthlyLimitMicroUsd: number | null;
  monthSpentMicroUsd: number;
  remainingMicroUsd: number | null;
  resetsAtMs: number;
}
export interface BillingAutoReload {
  eligible: boolean;
  enabled: boolean;
  /** Goes up with every change to it or its card. Without it, it can only be turned off. */
  revision?: number | null;
  thresholdMicroUsd: number | null;
  reloadAmountMicroUsd: number | null;
  card: ProviderWalletCardSummary | null;
  pausedReason: string | null;
  consecutiveFailures: number;
  nextAttemptAtMs: number | null;
  inFlightReload: boolean;
  /** Here whenever `eligible` is true. */
  limits: {
    minThresholdMicroUsd: number;
    minReloadMicroUsd: number;
    maxReloadMicroUsd: number;
  } | null;
}
export interface BillingRefundSummary {
  enabled: boolean;
  eligible: boolean;
  refundableMicroUsd: number;
  minRefundMicroUsd: number;
  openRequest: { requestedMicroUsd: number; createdAtMs: number } | null;
  /** How the last request ended. `customerMessage` is what staff wrote for the customer to read. */
  latestResult: {
    requestedMicroUsd: number;
    status: string;
    resolvedAtMs: number;
    customerMessage: string | null;
  } | null;
}
export interface ProviderBillingSnapshot {
  account: string;
  name: string;
  signIn: number;
  checkoutEnabled: boolean;
  paygEligible: boolean;
  minTopupUsd: number;
  plan?: BillingPlanView | null;
  /** `BillingPlanView.traceNotice` of the plan the account is on now. */
  traceNotice?: string;
  subscription?: BillingSubscriptionView | null;
  credits: BillingCreditSummary;
  availablePlans?: BillingPlanView[];
  canCheckoutSubscription: boolean;
  canChangeSubscription?: boolean;
  canCheckoutTopup: boolean;
  canOpenPortal: boolean;
  /** The service's page for getting help. */
  supportUrl?: string;
  /** Where credits can be bought. Absent from an older service, which sells them everywhere. */
  billingCountryGate?: { enforced: boolean; allowed: boolean; reason?: string | null } | null;
  /** Whether it has ever had a payment or a paid plan. Absent from an older service. */
  hasBillingHistory?: boolean;
  /**
   * Whether the service has opened the three below to this account. Without it none shows, but
   * for the switch that turns off automatic reload where it is on.
   */
  billingControlsEnabled?: boolean;
  spendLimit?: BillingSpendLimit | null;
  autoReload?: BillingAutoReload | null;
  refundSummary?: BillingRefundSummary | null;
  /**
   * The window's own: turning automatic reload on got no answer. The account is being read to
   * find out, or could not be, or shows no change yet, so that it may still be taken.
   */
  reloadUnsure?: 'checking' | 'unread' | 'pending';
  stillOn?: StillOn;
  /** The window's own: which reading of the account this is. */
  reading?: number;
  /** The window's own: a refund request turned automatic reload off since it was read. */
  offForRefund?: true;
  /**
   * The window's own: the highest revision a change was answered with since it was read, one to
   * automatic reload and one to the monthly limit. Turning it on or editing it changes both.
   */
  answeredRevision?: number;
  limitRevision?: number;
  /** The window's own: the saved card was not read since the terms that name it were opened. */
  cardUnchecked?: true;
}
export interface ProviderBillingList {
  accounts: string[];
  billing: ProviderBillingSnapshot[];
  transient?: Record<string, number>;
}
export interface BillingRedirectView {
  url: string;
}

/** Billing rail governing how a pay-as-you-go provider wallet is funded. */
export type ProviderWalletBillingRail =
  'stripe' | 'aws_marketplace' | 'postpaid' | 'unconfigured' | 'unknown';

/** Non-sensitive summary of a saved payment card (never PANs or fingerprints). */
export interface ProviderWalletCardSummary {
  brand?: string | null;
  last4?: string | null;
  expMonth?: number | null;
  expYear?: number | null;
}

/** One signed-in provider account's pay-as-you-go wallet (`provider_wallets`). */
export interface ProviderWallet {
  account: string;
  name: string;
  signIn: number;
  walletId: string;
  walletLabel: string;
  isTeam: boolean;
  balanceMicroUsd: number;
  creditLimitMicroUsd: number;
  heldMicroUsd: number;
  availableMicroUsd: number;
  lowBalance: boolean;
  canTopUp: boolean;
  billingRail: ProviderWalletBillingRail;
  hasSavedCard: boolean;
  cardSummary?: ProviderWalletCardSummary | null;
  minTopupUsd: number;
  billingUrl?: string | null;
}

/** What the host reads of its signed-in providers' wallets (`provider_wallets`). */
export interface ProviderWalletsList {
  accounts: string[];
  wallets: ProviderWallet[];
  transient?: Record<string, number>;
}

export type SavedCardTopupStatus =
  'succeeded' | 'requires_action' | 'processing' | 'failed' | 'unknown';

export interface SavedCardTopupView {
  paymentId: string;
  status: SavedCardTopupStatus;
  amountUsd: number;
  redirectUrl?: string | null;
  message?: string | null;
}

export interface CheckoutTopupView {
  checkoutUrl: string;
  sessionId: string;
}

export interface Snapshot {
  needsHuman?: NeedsHuman[];
  repoUrls?: Record<string, string>;
  outstandingRequests?: OutstandingRequest[];
  hostedRequests?: HostedRequestWait[];
  alerts: Record<string, number>;
  /** Undelivered peer events per thread. */
  inboxPending?: Record<string, number>;
  activity: Record<string, ThreadActivity>;
  threads: Thread[];
  items: Item[];
  queued: QueuedMessage[];
}

export interface ImportCandidate {
  source: 'codex' | 'cursor' | 'claude';
  path: string;
  cwd: string | null;
  title: string;
  modified: string;
}

export interface Attachment {
  path: string;
  name: string;
  mediaType: string;
}

export interface View {
  selected: string | null;
  settingsOpen: boolean;
  recordTab: string;
  activityOpen: boolean;
  paletteOpen: boolean;
}

export type KeyAction = keyof typeof keybindings;

export interface Policy {
  edits: 'auto' | 'ask';
  shell: 'auto' | 'ask';
}

export interface ModelOption extends ModelGroup {
  /** `<provider>/<model>`: the reference a thread stores. */
  id: string;
  /** The model id its provider serves. */
  model?: string;
  provider?: string;
  providerName?: string;
  api: ProviderApi;
  owner?: string | null;
  /** The provider that listed it, as `ModelList.errors` names one. */
  endpoint?: string;
  /** The reasoning efforts it takes, lowest first; empty when it takes none. */
  efforts?: string[];
  /** Provider-reported defaults and capabilities, when known by the host. */
  defaultContextWindow?: number;
  images?: boolean;
  tools?: boolean;
  /** Recommended fast Tab suggestion model; the only tier on older hosts. */
  nextMessage?: boolean;
  /** Other compatible model, explicitly offered by the host. */
  nextMessageCompatible?: boolean;
  /**
   * How the signed-in account gets it, when its service says (`modelOffer.ts`);
   * null where the host could not read it, or once it may have changed, until
   * the model is listed again.
   */
  offer?: ModelOffer | null;
}

/** `ModelOffer` in crates/harness/src/responses.rs. */
export interface ModelOffer {
  badge?: string;
  offerLabel?: string;
  /** Offered only while the account shares its data. */
  requiresTraceSharing: boolean;
  /** `included_with_payg` is included up to the plan's limit, then paid as used. */
  billingMode: 'included' | 'included_with_payg' | 'payg';
  /** Its use costs nothing and counts toward no limit. */
  isFree: boolean;
  isPromo: boolean;
  promoEndsAtMs?: number;
  /** Whether the account's next turn on it would be recorded; absent from older services. */
  recorded?: boolean;
}

/**
 * The group a model list entry's provider reads as: the providers one
 * sign-in adds read as one (`group_leads` in crates/core/src/provider.rs).
 * Absent from older hosts.
 */
export interface ModelGroup {
  /** The id of the provider that leads the group. */
  group?: string;
  /** The group's name: its lead's. */
  groupName?: string;
}

export interface ModelList {
  models: ModelOption[];
  /** Providers whose listing failed, and why; `providerName` from newer hosts. */
  errors: ({ endpoint: string; error: string; providerName?: string } & ModelGroup)[];
  /** Providers whose account is signed out, and what to do; newer hosts only. */
  unavailable?: ({ provider: string; providerName?: string; reason: string } & ModelGroup)[];
  /** Every provider the host has, by id, in its order; newer hosts only. */
  providers?: string[];
}

export type ProviderApi = 'responses' | 'messages' | 'interactions' | 'chat';

/** A place models run (`crates/core/src/provider.rs`). */
export interface ProviderConfig {
  id: string;
  name?: string;
  preset?: string;
  api: ProviderApi;
  baseUrl: string;
  auth?: 'bearer' | 'x-api-key' | 'x-goog-api-key';
  /** `none`, `env:VAR`, `file:PATH`, `session:ACCOUNT`, or `token` (a stored key, never shown). */
  credential: string;
  /** Changes when a stored key does; never the key. */
  tokenId?: string;
  dialect?: Record<string, unknown>;
  ownerDialects?: Record<string, Record<string, unknown>>;
  models?: {
    url?: string;
    ownedBy?: string[];
    exceptOwnedBy?: string[];
    prefixes?: string[];
    fixed?: string[];
  };
}

/** An OAuth sign-in providers use as `session:<account>` (crates/core/src/oauth.rs). */
export interface SignInConfig {
  name?: string;
  issuer: string;
  clientId: string;
  scopes?: string[];
  /** The server's endpoints, for one that publishes no OAuth metadata. */
  endpoints?: { authorization: string; token: string; revocation?: string };
  /** The loopback redirect, without its port. */
  redirect?: string;
  /** The server's page that shows the code to paste back. */
  codeRedirect?: string;
  authorizeParameters?: Record<string, string>;
  stateInTokenRequest?: boolean;
}

/** What a sign-in preset's service gives an account that signs up, as setup promotes it. */
export interface Offer {
  badge: string;
  title: string;
  text: string;
  /** Its picture's ground, a diagonal gradient's stops, in the service's colours. */
  ground?: string[];
  /** Its ground in light mode; unset, `ground`. */
  groundLight?: string[];
  /** Its mark's colours on that light-mode ground; unset, `mark`. */
  markLight?: string[];
  /** Its mark's colours there, top to bottom; the middle one is its pattern's. */
  mark?: string[];
  /** What its service connects to, in setup's line; unset, models. */
  serves?: string;
  /** The offer card's button, in place of "Sign in to" its name. */
  cta?: string;
  /** The slide's heading under its picture, which already shows the title; unset, the title. */
  tagline?: string;
  /** Its picture's display type, a line each: the first large. Unset, the title. */
  headline?: string[];
  /**
   * Its picture as several launch cards fanned together, each with its own display type and,
   * where it gives one, ground. Unset, the one card `headline` and `ground` draw. A card that
   * names a `model` shows only while the service's answer offers that model.
   */
  cards?: {
    model?: string;
    /** The model's own brand and its mark, a path on a 24-unit square. Unset, the service's. */
    brand?: string;
    icon?: string;
    headline: string[];
    ground?: string[];
  }[];
  /** Extra artwork kept separate for windows that can fan only two cards. */
  liveCards?: Offer['cards'];
  /** The models an account gets there; `free` marks those the offer gives at no cost. */
  models?: { name: string; free?: boolean }[];
  /** Display names for IDs in the service's answer. Feature the first if offered. */
  modelNames?: { id: string; name: string }[];
  /** Its service's logo, mark and name, for the picture's top: one SVG path. */
  logo?: { viewBox: string; path: string };
  /**
   * Where its service says whether it shows now (`provider_offer`): setup promotes it only
   * while that says so (`launchOffer.ts`). Unset, it always shows.
   */
  url?: string;
  /** What setup's card says while the offer is off or not known yet, with no badge. */
  off?: { title: string; text: string };
  /**
   * Promotions its service may run: the first whose `models` the service's answer all offers
   * leads with those models, shows only their cards, and says its own `tagline` and `serves`.
   */
  live?: { models: string[]; tagline?: string; serves?: string }[];
}

/** A way to add providers, offered in Settings. */
export interface ProviderPreset {
  id: string;
  name: string;
  description: string;
  connect: 'key' | 'sign-in' | 'local' | 'custom';
  keyUrl?: string;
  /**
   * How its API keys start. Absent when its keys carry no mark of their own, and from a host
   * that predates the field.
   */
  keyPrefixes?: string[];
  /**
   * Whether the variable its providers read their key from is set on the host. Absent from
   * older hosts.
   */
  keyInEnvironment?: boolean;
  signIn?: string;
  /** The sign-in it adds as `signIns[signIn]`. */
  oauth?: SignInConfig;
  /** Started with once set up: its key in the environment, or its account signed in. */
  default: boolean;
  /** The model to start with on its providers, when the default is one none serves. */
  recommendedModel?: string;
  /** Offered at first run, beside using your own providers. */
  firstRun?: boolean;
  /** What its service gives an account that signs up, promoted beside signing in at first run. */
  offer?: Offer;
  order: number;
  /** Offered as an experiment. */
  experimental?: boolean;
  /** What to know before using it, with a link to `noticeUrl`. */
  notice?: string;
  noticeUrl?: string;
  /**
   * Its owner's logo: the `d` of one SVG path on a 24×24 grid. The custom
   * preset has none, nor does an older host's that predates its logo.
   */
  icon?: string;
  /** Where its owner offers River Pilot's iPhone app. */
  iosAppUrl?: string;
  /** Data sharing endpoint declared by a sign-in preset, when supported. */
  sharing?: { url: string };
  /** Usage limits endpoint declared by a sign-in preset, when supported. */
  limits?: { url: string };
  /** Where its service keeps a signed-in account's invite. */
  referral?: { url: string };
  /** Pay-as-you-go wallet endpoints declared by a sign-in preset, when supported. */
  wallet?: { url: string; checkoutUrl?: string; savedCardUrl?: string };
  /** Account plan and self-serve billing endpoints declared by a sign-in preset, when supported. */
  billing?: {
    accountUrl: string;
    plansUrl?: string;
    checkoutSubscriptionUrl?: string;
    changeSubscriptionUrl?: string;
    checkoutTopupUrl?: string;
    portalUrl?: string;
    spendLimitUrl?: string;
    autoReloadUrl?: string;
    autoReloadSetupUrl?: string;
    refundRequestsUrl?: string;
    product?: string;
  };
  providers: ProviderConfig[];
}

export interface Project {
  root: string;
  name: string;
}

export interface Worktree {
  path: string;
  branch: string | null;
  head: string | null;
  primary: boolean;
  owner: string | null;
}

export interface ModelInfo {
  contextWindows: number[];
  windows: Record<string, { header?: string; modelId?: string }>;
}

/** Whether a linked host may run commands here with `river-pilot exec`. */
export type HostAccess = 'allow' | 'off';

export interface StatusBarConfig {
  left?: string[];
  right?: string[];
  hide?: string[];
}

export interface Config {
  /** First chord of each action a client older than `keybindings` knows. */
  keys: Partial<Record<KeyAction, string>>;
  /** The host's shortcut table and the problems in its `keybindings.toml`. Absent from an older daemon. */
  keybindings?: {
    /** Every action's chords, with `cmd` for Command and `ctrl` for Control. Absent from a host older than `ctrl` meaning Control. */
    chords?: Partial<Record<KeyAction, string[]>>;
    /** The same table spelled with `mod` for either key, for clients older than `chords`. */
    bindings: Partial<Record<KeyAction, string[]>>;
    errors: string[];
  };
  defaultModel: string;
  /** Absent on daemons that predate the distinction in window snapshots. */
  defaultModelExplicit?: boolean;
  defaultEffort: string;
  defaultWorkspace: string;
  policy: Policy;
  notifications: { onIdle: boolean; onWaiting: boolean; onFailed: boolean; sound: string };
  models: Record<string, ModelInfo>;
  /** Reviewer for `role: "reviewer"` spawns with no model: a listed model ID or nickname. */
  review: { model: string };
  /** Reviewer effort, empty for the starting thread's; absent on older daemons, which hide the setting. */
  reviewEffort?: { effort: string };
  /** Host's Tab completion model, empty when unset. Older hosts omit settings they don't support. */
  nextMessage?: { model: string };
  layout: { mirror: boolean };
  editor: { fontSize: number; lineHeight: number };
  /** Absent on older daemons: keep 14 px chat text and do not send chat patches. */
  chat?: { fontSize: number };
  /** Absent on older daemons: keep tables in the text column and do not offer the setting. */
  chatTables?: { fullWidth: boolean };
  /** Absent on older daemons: keep LTR chat prose and do not offer the setting. */
  chatDirection?: { mode: 'ltr' | 'auto' | 'rtl' };
  /** Absent on older daemons: name the warp ahead of the title and do not offer the setting. */
  titleBar?: { warpName: boolean };
  /**
   * Sidebar list preferences (`sidebar.toml`). Absent on older daemons: fold idle threads as
   * before and do not offer the setting.
   */
  sidebar?: { foldIdle: boolean };
  /**
   * Optional sidebar tabs (`sidebar-tabs.toml`). Absent on older daemons: no Needs you tab, and
   * Settings does not offer it.
   */
  sidebarTabs?: { needsYou: boolean };
  /**
   * Whether a persistent thread's replies in a turn no input from the user reached fold into the
   * turn's work (`background-replies.toml`). The daemon records them as `display: 'background'`.
   * Absent on older daemons: nothing folds, and Settings does not offer the setting.
   */
  backgroundReplies?: { fold: boolean };
  /**
   * Whether a web link the user opens goes to the default browser instead of a browser tab
   * (`web-links.toml`). Absent on older daemons: links open in a browser tab, and Settings does
   * not offer the setting.
   */
  webLinks?: { defaultBrowser: boolean };
  /**
   * Whether a plain click on a pull request link goes to the default browser instead of its
   * thread's PRs tab (`pr-links.toml`). Absent on older daemons: it goes to the PRs tab, and
   * Settings does not offer the setting.
   */
  prLinks?: { defaultBrowser: boolean };
  /**
   * Brief authoring preferences (`briefs.toml`). Absent on older daemons:
   * threads author Markdown briefs and Settings does not offer the toggle.
   */
  briefs?: { richHtml: boolean };
  /** Absent on older daemons: use the built-in status bar widgets and order. */
  statusBar?: StatusBarConfig;
  worktrees: {
    branchPrefix: string;
    location: 'adjacent' | 'managed' | 'custom';
    directory: string;
  };
  archiveDirectory: string;
  providers: ProviderConfig[];
  /** Absent on older daemons. */
  signIns?: Record<string, SignInConfig>;
  harness: {
    graceMs: number;
    slurpMs: number;
    heartbeatSecs: number;
    compactionThreshold: number;
    compactionKeepTokens: number;
    compactionKeepMessages: number;
    persistentCompactionKeepTokens: number;
    persistentCompactionKeepMessages: number;
    reservedOutputTokens: number;
  };
  /**
   * Phones over the older `wss://` path (`phones.toml`). Absent from an older
   * daemon's config; a daemon that has `connections` keeps it only for phones
   * paired before.
   */
  phones?: PhonesConfig;
  /**
   * Phones over Iroh (`connections.toml`): absent from a daemon from before
   * Iroh, `null` from one with no `connections.toml` yet (phones never
   * allowed), which reads as the defaults.
   */
  connections?: ConnectionsConfig | null;
  /**
   * While `phones.toml`'s phones are still to move to `connections.toml`
   * (it is there, and `connections` is null), the address the move waits to
   * find, `''` for none; the daemon then takes no `connections` change.
   * Absent or null otherwise.
   */
  phonesMoving?: string | null;
  /**
   * A move from `phones.toml` (automatic, or `phone_migrate`) wrote this
   * computer's `connections.toml`, whatever address it named. A fresh install
   * never reads as moved, even with a `phones.toml` an older window's "off"
   * wrote later.
   */
  phonesMoved?: boolean;
  /**
   * River Pilot's own relays are chosen. `connections` then says public ones,
   * which a build without them uses. Absent from an older daemon.
   */
  hostedRelays?: boolean;
  /** The river-pilot-daemon this River Pilot drives instead of running its own core. */
  attach: { host: string; command: string[] };
  /** Limits and endpoint for agents' web_search tool. Absent from an older daemon's config. */
  webSearch?: { dailyLimit: number; threadDailyLimit: number; baseUrl: string };
  /** Tab sends a message after the running turn. Absent from an older daemon's config: off. */
  sendAfterTurn?: { enabled: boolean };
  /**
   * Opt-in automatic overflow from a free/trace-shared provider to wallet credits on
   * `429 quota_exhausted` (`provider-overflow.toml`). Default `false`; absent on older daemons.
   */
  autoOverflowToWallet?: boolean;
  /**
   * Which linked hosts, by host id, may run commands here (`host-access.toml`);
   * a host not listed is off by default until explicitly allowed. Absent from a
   * daemon from before `river-pilot exec`.
   */
  hostAccess?: { hosts: Record<string, HostAccess> };
  /** Whether this daemon serves a shared team account (`shared-daemon.toml`). Absent from older daemons. */
  sharedDaemon?: { enabled: boolean };
  /** Merged-worktree cleanup (`worktree-cleanup.toml`). Absent from an older daemon's config: not offered. */
  worktreeCleanup?: WorktreeCleanup;
  /** Whether River Pilot checks for updates on its own (`updates.toml`). Absent from an older daemon's config. */
  updates?: { automatic: boolean; asked?: boolean };
  /** What the user lets the memory agent do on its own (`memory-agent.toml`). Absent from an older daemon's config. */
  memoryAgent?: { autonomous: boolean };
  /** Opt-in agent memory (`memory.toml`). Absent from an older daemon's config: off. */
  memory?: {
    enabled: boolean;
    defaults: MemoryParticipation;
    inference: { enabled: boolean };
    /** The memory agent; absent from a daemon older than it. */
    agent?: { enabled: boolean };
  };
  keepAwake: boolean;
  warpStyling: boolean;
  /** Enable Code Mode (`exec` QuickJS subprocess + minimal RISC toolset) by default for new threads. */
  codeMode: boolean;
  /** Opt-in interactive HTML page replies (`river-pilot.reply`) and `interactive-page` skill. */
  pageReplies: boolean;
  /** Experimental Daily page. */
  daily: boolean;
  pigeonPost: boolean;
  search: { toolOutput: boolean };
  /** Which web search agents get (`web-search-mode.toml`). Absent from an older daemon's config. */
  webSearchMode?: WebSearchModeConfig;
}

export type SearchMode = 'hosted' | 'serper' | 'none';

export interface WebSearchModeConfig {
  /** Absent until chosen: provider-hosted search. */
  mode?: SearchMode;
  /** In hosted mode, models without hosted search use Serper while a key is saved. */
  serperFallback: boolean;
  hosted: HostedSearchConfig;
}

/** The provider-hosted search's options (OpenAI and Claude). */
export interface HostedSearchConfig {
  /** Claude: searches per turn. */
  maxUses: number;
  /** OpenAI: how much search content the model gets. */
  contextSize: 'low' | 'medium' | 'high';
  allowedDomains: string[];
  blockedDomains: string[];
  anthropicTool: 'auto' | 'web_search_20260318' | 'web_search_20250305';
  /** Model-name prefixes under zero data retention; they get the direct tool. */
  anthropicDirectModels: string[];
}

export interface Publication {
  name: string;
  description: string;
  /** Logins or `@domain`s; omitted or empty admits the whole tailnet. */
  audience?: string[];
  instructions: string;
}

/** Where phones connect straight to this host. Off by default. */
export interface PhonesConfig {
  enabled: boolean;
  /** What phones dial: an IP address, or a name such as this machine's Tailscale MagicDNS name. */
  address: string;
  port: number;
}

/** Which relays phones may use: n0.computer's public ones, none, or the user's own https URLs. */
export type RelaysSetting = 'public' | 'none' | string[];
/** How phones find this computer's relay: n0.computer's DNS, none, or the user's own https URL. */
export type LookupSetting = 'public' | 'none' | string;
/** Where the endpoint listens: every interface, or only these IP addresses. */
export type ListenSetting = 'all' | string[];

/** `connections.toml`: phones over Iroh. Off by default. */
export interface ConnectionsConfig {
  phones: boolean;
  relays: RelaysSetting;
  /** Absent: n0.computer's DNS with public or hosted relays, none otherwise. */
  lookup?: LookupSetting;
  listen: ListenSetting;
  /** UDP; 0 until the first start picks one and saves it. */
  port: number;
  /**
   * Router port mapping (UPnP, NAT-PMP, PCP), only ever with every network
   * interface. Absent: off by default on fresh installs and migrated installs
   * alike, opt-in with `true`.
   */
  portMapping?: boolean;
}

/**
 * The same as this window shows and changes it: `hosted` where River Pilot's
 * own relays are chosen, which the daemon never sends (`Config.hostedRelays`).
 */
export type ShownConnections = Omit<ConnectionsConfig, 'relays'> & {
  relays: RelaysSetting | 'hosted';
};

/** A fresh install's `connections.toml`, as the daemon reads a missing one. */
export const DEFAULT_CONNECTIONS: ConnectionsConfig = {
  phones: false,
  relays: 'public',
  listen: 'all',
  port: 0,
};

/** The daemon's Iroh endpoint for phones, as `phones` and `river-pilot-phones` report it. */
export type PhoneEndpoint =
  | { state: 'off' }
  | { state: 'starting' }
  | {
      state: 'ready';
      /** Its endpoint id: public, it is in every pairing link. */
      id: string;
      port: number;
      /** The relay it is connected to (a URL), once it is. */
      homeRelay: string | null;
      /** Its direct addresses, `ip:port`. */
      addrs: string[];
      /** Sockets its settings asked for that it could not bind. */
      missing: string[];
      /** Each home relay's connection; none while it uses no relay or has not picked one. */
      relays?: PhoneRelay[];
      /** iroh's latest check of the network, once one has run. */
      network?: PhoneNetwork | null;
    }
  | { state: 'failed'; port: number; error: string; portInUse: boolean };

/** A home relay's connection, as the endpoint reports it. */
export interface PhoneRelay {
  url: string;
  state: 'connecting' | 'connected' | 'unreachable';
  /** Why it is unreachable, as iroh words it. */
  error?: string;
}

/** iroh's latest check of the network: whether UDP reaches the internet, and this computer's public addresses. */
export interface PhoneNetwork {
  udpV4: boolean;
  udpV6: boolean;
  publicV4?: string;
  publicV6?: string;
}

/** The older `wss://` listener, as `phones` and `river-pilot-phones` report it. */
export type PhoneListener =
  | { state: 'off' }
  | { state: 'waiting'; address: string; port: number; error: string }
  | { state: 'listening'; address: string; port: number; bound: string[]; private: boolean };

export type PhonePlatform = 'ios' | 'android' | 'other';

/** A paired phone, as the devices list shows it (`phones::Phone`). */
export interface PairedPhone {
  id: string;
  name: string;
  platform: PhonePlatform;
  pairedAt: string;
  /** Its model, OS and app version as its latest Iroh hello reported them; none from an older app. */
  model?: string;
  os?: string;
  appVersion?: string;
  /** Whether it has a connection now, on either path. */
  connected: boolean;
  /** How its live or latest connection came. */
  path?: 'direct' | 'relayed' | 'wss';
  /** The address this computer saw: a direct path's remote address, or the TCP peer for `wss://`. */
  ip?: string;
  /** What network `ip` is on, as the daemon classed it. */
  ipKind?: PhoneAddress['kind'];
  /** The relay a relayed connection goes through, by its host name. */
  relay?: string;
  /** The public address the phone reports for itself: its word only, never verified. */
  reportedIp?: string;
  lastActiveAt?: string;
  lastSeenAt?: string;
  /** Display name of the linked computer that requested this phone's direct pairing, if any. */
  pairedVia?: string;
}

/** River Pilot's own relays, which only some builds offer. */
export interface HostedRelays {
  relays: string[];
  /** Whether they are chosen, for the `connections` that come with it. */
  chosen: boolean;
  /** Why this computer is not using them though its settings ask for them. */
  without: 'down' | null;
}

/** What Settings → Phones shows, as `phones` and `river-pilot-phones` report it. */
export interface PhoneStatus {
  /** `phones.toml`, for the older `wss://` path. */
  setting?: PhonesConfig;
  connections: ConnectionsConfig | null;
  endpoint: PhoneEndpoint;
  listener: PhoneListener;
  /** `relays` while the once-only migration notice is still to show. */
  notice?: 'relays' | null;
  /** Another endpoint with this computer's key is on the relay. */
  duplicateKey?: boolean;
  /** `null` in a build that offers none; absent from an older daemon. */
  hosted?: HostedRelays | null;
  /**
   * The daemon turns phones off by itself once none is paired. One from
   * before that leaves it out, and the user needs the switch.
   */
  rests?: boolean;
  phones: PairedPhone[];
}

/** A phone paired with a daemon from before Iroh, as it lists them. */
export interface PairedPhoneV1 {
  id: string;
  name: string;
  platform: PhonePlatform;
  publicKey: string;
  pairedAt: string;
  lastSeenAt?: string;
  connected: boolean;
}

/** What a daemon from before Iroh reports for phones. */
export interface PhoneStatusV1 {
  /** The setting the daemon applies; absent from an older daemon. */
  setting?: PhonesConfig;
  listener: PhoneListener;
  phones: PairedPhoneV1[];
}

/** An address of this machine a phone might reach it at. */
export interface PhoneAddress {
  address: string;
  kind: 'magicDns' | 'tailscale' | 'vpn' | 'lan' | 'public';
  interface: string;
  private: boolean;
}

/** A one-time pairing code, as a link and a QR code. */
export interface PhonePairing {
  offer: string;
  link: string;
  svg: string;
  text: string;
  /** Unix milliseconds. */
  expiresAt: number;
  /** The first relay the link names, if any. Absent from an older daemon. */
  relay?: string | null;
}

/** A phone that presented a code and waits for Allow, as one attempt. */
export interface PhoneAttempt {
  state: 'awaitingApproval';
  /** What Allow and Deny name, so a click on a prompt that changed does nothing. */
  attempt: string;
  /** As the daemon cleaned it. */
  name: string;
  platform: PhonePlatform;
  model: string;
  os: string;
  appVersion: string;
  /** The six digits this connection shows, on both ends. */
  digits: string;
  /** Whole seconds the code has left by the daemon's clock, rounded up: 0 once it expired. */
  remaining: number;
}

export type PhoneOfferState =
  /**
   * `remaining`: whole seconds left by the daemon's clock, rounded up, 0
   * once expired: what the countdown shows. A daemon from before Iroh sends
   * none. `relay`: the first this computer uses now, if any. Absent from an
   * older daemon.
   */
  | { state: 'open'; expiresAt: number; remaining?: number; relay?: string | null }
  | { state: 'pairing' }
  | PhoneAttempt
  | { state: 'paired'; device: string; name: string }
  /** The phone waiting for Allow cancelled. */
  | { state: 'cancelled' }
  /** Two phones presented it: both were refused. */
  | { state: 'leaked' }
  | { state: 'expired' }
  | { state: 'denied' }
  /** Dropped for a newer code. */
  | { state: 'replaced' }
  /** Ended some other way: phones turned off, or the phone was revoked. */
  | { state: 'closed' };

export const defaultConfig: Config = {
  keys: {},
  defaultModel: 'claude-opus-5-5',
  defaultWorkspace: '',
  defaultEffort: 'high',
  policy: { edits: 'auto', shell: 'auto' },
  notifications: { onIdle: true, onWaiting: true, onFailed: true, sound: 'Glass' },
  models: {
    'claude-*': { contextWindows: [1_000_000], windows: {} },
    'claude-haiku-4-5*': { contextWindows: [200_000, 1_000_000], windows: {} },
    'claude-opus-4-5*': { contextWindows: [200_000, 1_000_000], windows: {} },
    'claude-sonnet-4-5*': { contextWindows: [200_000, 1_000_000], windows: {} },
    'gemini-3.8-flash': { contextWindows: [1_000_000, 200_000], windows: {} },
    'gemini-4-*': { contextWindows: [1_000_000, 200_000], windows: {} },
    'gemini-4-argon': { contextWindows: [1_048_576], windows: {} },
    'gemini-helium': { contextWindows: [1_000_000, 200_000], windows: {} },
    'gpt-*': { contextWindows: [272_000, 1_000_000], windows: {} },
    'gpt-5.5': { contextWindows: [400_000, 1_000_000], windows: {} },
    'muse-wonder-*': { contextWindows: [1_048_576], windows: {} },
  },
  review: { model: 'gpt-6-astra' },
  layout: { mirror: false },
  editor: { fontSize: 11, lineHeight: 1.1 },
  chat: { fontSize: 14 },
  chatTables: { fullWidth: true },
  chatDirection: { mode: 'ltr' },
  titleBar: { warpName: true },
  sidebar: { foldIdle: true },
  sidebarTabs: { needsYou: false },
  backgroundReplies: { fold: false },
  webLinks: { defaultBrowser: false },
  prLinks: { defaultBrowser: false },
  briefs: { richHtml: false },
  statusBar: {},
  webSearch: { dailyLimit: 10_000, threadDailyLimit: 50, baseUrl: 'https://google.serper.dev' },
  worktrees: { branchPrefix: 'river-pilot/', location: 'adjacent', directory: '' },
  archiveDirectory: '',
  providers: [
    {
      id: 'openai',
      name: 'OpenAI',
      preset: 'openai',
      api: 'responses',
      baseUrl: 'https://api.openai.com/v1',
      auth: 'bearer',
      credential: 'env:OPENAI_API_KEY',
    },
    {
      id: 'anthropic',
      name: 'Anthropic',
      preset: 'anthropic',
      api: 'messages',
      baseUrl: 'https://api.anthropic.com/v1',
      auth: 'x-api-key',
      credential: 'env:ANTHROPIC_API_KEY',
    },
    {
      id: 'google',
      name: 'Google',
      preset: 'google',
      api: 'interactions',
      baseUrl: 'https://generativelanguage.googleapis.com/v1beta',
      auth: 'x-goog-api-key',
      credential: 'env:GEMINI_API_KEY',
    },
  ],
  harness: {
    graceMs: 1500,
    slurpMs: 50,
    heartbeatSecs: 600,
    compactionThreshold: 0.8,
    compactionKeepTokens: 20_000,
    compactionKeepMessages: 4,
    persistentCompactionKeepTokens: 5_000,
    persistentCompactionKeepMessages: 1,
    reservedOutputTokens: 20_000,
  },
  phones: { enabled: false, address: '', port: 8722 },
  connections: null,
  attach: { host: '', command: [] },
  sendAfterTurn: { enabled: false },
  worktreeCleanup: { merged: false, afterHours: 24, keep: 'uncommittedChanges' },
  memory: {
    enabled: false,
    defaults: { consume: true, capture: true },
    inference: { enabled: false },
  },
  keepAwake: true,
  warpStyling: false,
  codeMode: false,
  pageReplies: false,
  daily: false,
  pigeonPost: false,
  search: { toolOutput: false },
  webSearchMode: {
    serperFallback: true,
    hosted: {
      maxUses: 5,
      contextSize: 'medium',
      allowedDomains: [],
      blockedDomains: [],
      anthropicTool: 'auto',
      anthropicDirectModels: ['claude-opus-5-5'],
    },
  },
};

export type Action =
  | {
      action: 'dismiss_need' | 'restore_need' | 'complete_need';
      id: string;
      need: string;
      version?: string;
    }
  | { action: 'select_thread'; id: string | null }
  | { action: 'fork_thread'; id: string; item?: string }
  | { action: 'fork_to_host'; id: string; item?: string; host: string }
  | {
      action: 'set_model';
      id: string;
      model: string;
      effort: string;
      contextWindow?: number | null;
      window?: number;
    }
  | { action: 'set_title'; id: string; title: string }
  | { action: 'finish_delegation'; id: string }
  | { action: 'make_independent'; id: string }
  | { action: 'set_parent'; id: string; parent: string }
  | { action: 'set_delegate'; id: string; delegate: boolean }
  | { action: 'set_code_mode'; id: string; codeMode: boolean }
  | { action: 'set_flag'; id: string; flag: string; enabled: boolean }
  | { action: 'set_unread'; id: string; unread: boolean }
  | { action: 'dismiss_alert'; id: string; item: string }
  | { action: 'dismiss_error'; id: string; item: string }
  | { action: 'report_error'; id: string; error: string }
  | { action: 'dismiss_notice'; notice: string }
  | { action: 'set_instructions'; id: string; instructions: string }
  | { action: 'set_scratchpad'; id: string; text: string; revision: number }
  | { action: 'open_document'; id: string; document: string }
  | { action: 'move_thread'; id: string; position: number; warp: string | null }
  | { action: 'move_warp'; warp: string; placement: Thread['placement']; before: string | null }
  | { action: 'create_warp'; name: string; threads: string[]; color?: number }
  | { action: 'update_warp'; warp: string; name?: string; color?: number }
  | { action: 'daily'; op: DailyOp }
  | { action: 'memory'; op: MemoryOp }
  | { action: 'assign_warp'; id: string; warp: string | null }
  | { action: 'delete_warp'; warp: string }
  | { action: 'close_thread'; id: string; ifUntitled?: boolean }
  | { action: 'set_placement'; id: string; placement: Thread['placement'] }
  | {
      action: 'place_with_undo';
      id: string;
      from: Thread['placement'];
      placement: 'backlog' | 'retired';
      token: string;
      at?: number;
    }
  | { action: 'undo_placement'; id: string; token: string; at?: number }
  | { action: 'set_hold'; id: string; hold: string }
  | { action: 'set_persistent'; id: string; persistent: { tickSecs: number } | null }
  | {
      action: 'save_draft';
      id: string;
      draft: string | null;
      scroll: number | null;
      scrollAnchor?: Thread['scrollAnchor'];
    }
  | {
      action: 'resume';
      id: string;
      request: string;
    }
  | {
      action: 'send';
      id: string;
      request?: string;
      prompt: string;
      skills: Skill[];
      attachments: Attachment[];
      delivery?: 'queue' | 'steer' | 'now';
    }
  | {
      action: 'edit_queued';
      id: string;
      request: string;
      prompt?: string;
      attachments?: Attachment[];
      editing: boolean;
    }
  | { action: 'delete_queued'; id: string; request: string }
  | {
      action: 'send_queued';
      id: string;
      request: string;
      delivery: 'now' | 'steer';
      prompt?: string;
      attachments?: Attachment[];
    }
  | { action: 'stop'; id: string }
  | { action: 'roll'; id: string; note?: string }
  | { action: 'stop_all'; includeActing?: boolean }
  | { action: 'resume_all' }
  | { action: 'kill_thread'; id: string }
  | { action: 'kill_thread_and_tools'; id: string }
  | { action: 'delete_thread'; id: string }
  | { action: 'cancel_tool'; id: string; call: string }
  | {
      action: 'approve';
      id: string;
      request: string;
      allow: boolean;
      answers: Record<string, string>;
      /** Also allow the request's rule for the rest of the thread (`approve_for_thread`). */
      for_thread?: true;
    }
  | { action: 'revoke_grant'; id: string; rule: string }
  | {
      action: 'set_view';
      settingsOpen?: boolean;
      recordTab?: string;
      activityOpen?: boolean;
      paletteOpen?: boolean;
    }
  | { action: 'set_config'; patch: unknown }
  /** Usage analytics on or off, or the user's own token, under a new version: the only way to change them. */
  | { action: 'set_usage'; on?: boolean; token?: string }
  | { action: 'preview_sound'; sound: string };
export interface Skill {
  name: string;
  path: string;
  description: string;
}
export interface InvalidSkill {
  path: string;
  error: string;
}
export interface RuntimeEvent {
  outstandingRequests?: OutstandingRequest[];
  threadId: string;
  kind:
    | 'reply'
    | 'notification'
    | 'item'
    | 'status'
    | 'modelItem'
    | 'compaction'
    | 'call'
    | 'thread'
    | 'threadDeleted'
    | 'edit'
    | 'command'
    | 'head'
    | 'usage'
    | 'context'
    | 'compacted'
    | 'compacting'
    | 'tools'
    | 'skillRead'
    | 'execTrace'
    | 'execProgress'
    | 'queue'
    | 'inbox'
    | 'retry';
  retry?: RetryState | null;
  pending?: number;
  compacting?: boolean;
  running?: string[];
  waiting?: boolean;
  discarded?: string[];
  activity?: ThreadActivity;
  queued?: QueuedMessage[];
  /** On `queue`: the messages the user took off the queue (`request_outcomes`). */
  canceled?: string[];
  thread?: Thread;
  /** On `threadDeleted`: the thread was deleted, not just dropped, so its id never returns. */
  deleted?: boolean;
  items?: Item[];
  item?: Item;
  itemId?: string;
  human?: boolean;
  to?: string;
  status?: Status;
  used?: number;
  window?: number;
  trigger?: number;
  estimated?: boolean;
  compactions?: number;
  breakdown?: ThreadStats['context'];
  callId?: string;
  entries?: ExecTraceEntry[];
  emittedPreview?: string;
  rawNestedOutputBytes?: number;
  payload?: unknown;
}

/** One warp's (or no warp's) part of an analytics window, split by top-level and subagent threads. */
export interface AnalyticsGroup {
  warp: string | null;
  subagent: boolean;
  /** Time-weighted average of sampling threads per bucket. */
  sampling: number[];
  input: number[];
  cachedInput: number[];
  cacheWrite: number[];
  output: number[];
  /** Web searches sent per bucket; missing from a host without them. */
  searches?: number[];
}

/** One thread's web searches in an analytics window. */
export interface AnalyticsSearchThread {
  thread: string;
  /** The thread's title on the host that owns it. */
  title?: string;
  warp: string | null;
  subagent: boolean;
  count: number;
  /** Its newest search in the window (RFC 3339). */
  last: string;
}

/** How a provider reached a model (`river_pilot_harness::RouteKind`). */
export type LatencyRouteKind = 'direct' | 'gateway' | 'local';

/** Sparse logarithmic histogram (`analytics::LogHistogram`). */
export interface LatencyHistogram {
  count: number;
  min: number;
  max: number;
  sum: number;
  bins?: [number, number][];
}

/** One active `(host, provider, route, model, effort, subagent)` latency cell. */
export interface LatencyCell {
  host: string;
  provider: string;
  providerName: string;
  route: LatencyRouteKind;
  model: string;
  effort?: string;
  subagent: boolean;
  n: number;
  retried?: number;
  ttft?: LatencyHistogram;
  firstVisible?: LatencyHistogram;
  total?: LatencyHistogram;
  /** Decode speed in tenths of output tokens/sec (`DECODE_TPS_SCALE = 10`). */
  decodeTps?: LatencyHistogram;
}

/** Sparse non-empty per-bucket latency entry referencing `AnalyticsLatency.summary[cell]`. */
export interface LatencyBucket {
  bucket: number;
  cell: number;
  ttft?: LatencyHistogram;
  firstVisible?: LatencyHistogram;
  total?: LatencyHistogram;
  decodeTps?: LatencyHistogram;
}

/** Model latency histograms for one analytics window (`analytics::Latency`). */
export interface AnalyticsLatency {
  summaryGamma: number;
  bucketGamma: number;
  summary?: LatencyCell[];
  buckets?: LatencyBucket[];
  /** Included hosts whose build omitted latency analytics. */
  missing?: string[];
  /** Eligible window calls lacking a recorded `effort` (legacy rows). */
  legacyMissingEffort?: number;
  /** Eligible window calls lacking a recorded `firstVisibleAt` (legacy rows). */
  legacyMissingVisible?: number;
}

/** The daemon's `analytics` answer: bucketed series for one window. */
export interface AnalyticsSeries {
  from: string;
  to: string;
  /** Bucket size in seconds. */
  bucket: number;
  count: number;
  groups: AnalyticsGroup[];
  /** The most threads sampling at once in each bucket. */
  peaks: { all: number[]; topLevel: number[]; subagent: number[] };
  today: {
    topLevel: { tokens: number; seconds: number };
    subagent: { tokens: number; seconds: number };
  };
  inFlight: { topLevel: number; subagent: number };
  /** With every linked host asked: each host, and whether its series is included. */
  hosts?: { host: string; name: string; included: boolean; reason?: string }[];
  /** The peaks add each host's own peak: an upper bound across hosts. */
  peaksSummed?: boolean;
  /** Web searches sent to Serper; missing from a host without them. */
  webSearch?: {
    today: { topLevel: number; subagent: number };
    /**
     * The counted hosts' daily limits and their usage counters' counts
     * against them, added up; each host's count resets at its own midnight.
     */
    quota: { used: number; limit: number };
    /** Each scope's threads with the most searches in the window, most first. */
    threads: AnalyticsSearchThread[];
    /** Included hosts whose build records no searches. */
    missing?: string[];
  };
  /** Per-(model, effort, provider, route) latency histograms; omitted by older daemons. */
  latency?: AnalyticsLatency;
  /**
   * When the counted hosts' first recorded request was made (RFC 3339):
   * how far back the page scrolls. Missing from a host without history.
   */
  first?: string;
  /**
   * Changes when the counted hosts' recorded history changes under the
   * window (deleted or replaced, threads regrouped, a host joining or
   * dropping out): pages of older windows are read again.
   */
  history?: string;
}

export interface WorktreeCleanup {
  /** Remove a thread's worktree once its pull request merged and its threads idled `afterHours`. */
  merged: boolean;
  afterHours: number;
  /** What in a worktree keeps it. */
  keep: 'uncommittedChanges' | 'anyLocalFiles';
}

/** What the last merged-worktree cleanup sweep did (`worktree_cleanup_report`). */
export interface WorktreeCleanupReport {
  manual: boolean;
  startedAt: string;
  finishedAt: string;
  removed: number;
  kept: number;
  failed: number;
  entries: {
    path: string;
    branch: string | null;
    threads: { id: string; title: string }[];
    outcome: 'removed' | 'failed' | 'kept';
    reason: string;
    pullRequest?: string;
  }[];
  /** Why the sweep as a whole failed, when it did. */
  error?: string;
}

/** One daemon's memory at one time (`process::Reading`). */
export interface MemoryReading {
  at: string;
  rssBytes: number;
  /** Absent where the system does not say (macOS). */
  swapBytes?: number;
  /** The physical footprint Activity Monitor shows; macOS daemons only. */
  footprintBytes?: number;
}

/** A daemon's memory and its machine's, now (`process_memory`). */
export interface ProcessMemory {
  now: MemoryReading;
  machine: {
    totalBytes: number;
    availableBytes: number;
    swapTotalBytes: number;
    swapFreeBytes: number;
  };
}

/** Audience scope supported by an artifact sharing provider. */
export type ShareAudienceKind = 'org' | 'emails' | 'repo_access' | 'anyone_with_link' | 'custom';

/** Artifact types that can be shared via daemon sharing workflows. */
export type ShareTargetKind = 'file' | 'brief' | 'plan';

/** Feature capabilities reported by a sharing provider. */
export interface ShareProviderCapabilities {
  browserUrl: boolean;
  authGated: boolean;
  liveUpdates: boolean;
  offlineDurable: boolean;
  supportsEmailAcl: boolean;
}

/** Availability and setup state of a sharing provider. */
export type ShareProviderStatus =
  | { kind: 'ready' }
  | { kind: 'sign_in_required'; account: string; label: string }
  | { kind: 'unconfigured'; hint: string };

/** One audience choice advertised by a sharing provider (`share_providers`). */
export interface ShareAudienceOption {
  kind: ShareAudienceKind;
  label: string;
}

/** Metadata and current readiness of one sharing provider (`share_providers`). */
export interface ShareProviderInfo {
  id: string;
  label: string;
  audienceKind: ShareAudienceKind;
  audienceLabel: string;
  supportedAudiences?: ShareAudienceOption[];
  capabilities: ShareProviderCapabilities;
  status: ShareProviderStatus;
  /** What the user should know about a link's earlier versions. */
  historyNote?: string;
  /** What revoking does, where it differs from ending access at once. */
  revokeNote?: string;
  /** Only on a provider of public snapshots, which are confirmed and checked one by one. */
  publicPolicy?: { publishEnabled: boolean; publicViewOrigin?: string };
}

/** An image a link describes instead of showing (`share_preview`). */
export interface ShareImageLeftOut {
  name: string;
  alt: string;
  reason: string;
}

/** An image a link can hold, as it would be uploaded (`share_preview`). */
export interface ShareImage {
  /** Names the exact content the user is shown. */
  sha256: string;
  name: string;
  alt: string;
  path: string;
  /** It is outside the document's project, so it is uploaded only if picked. */
  elsewhere: boolean;
  sizeBytes: number;
  thumbnail: string;
  /** The user has not decided on it for this link, or it changed since. */
  isNew: boolean;
  /** Whether it is uploaded unless the user says otherwise. */
  picked: boolean;
}

/** The user's picks for a link, by `sha256`. */
export interface ShareImageChoices {
  include: string[];
  leaveOut: string[];
}

/** What a link would hold, read before publishing it (`share_preview`). */
export interface SharePreview {
  /** The link does not hold the document as it is now, also when only an image changed. */
  isBehind?: boolean;
  /** Absent on a daemon that cannot upload images. */
  images?: ShareImage[];
  leftOut: ShareImageLeftOut[];
  /** What the text says about the user's computers and they have not confirmed. */
  paths: string[];
  title?: string;
  filename?: string;
  contentType?: string;
  sizeBytes?: number;
  /** Names exactly this content, title, account and choice of images, to publish no other. */
  confirmationDigest?: string;
}

/** One shared artifact link tracked by a daemon (`share_list`, `share_create`, etc.). */
export interface ArtifactShare {
  id: string;
  host: string;
  threadId?: string | null;
  provider: string;
  providerLabel: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  title: string;
  url: string;
  audienceKind: ShareAudienceKind;
  audienceLabel: string;
  audienceEmails: string[];
  liveSync: boolean;
  liveSyncError?: string;
  revision: number;
  sha256: string;
  localChanged: boolean;
  state:
    'active' | 'submitted_pending' | 'pending_publish' | 'pending_revoke' | 'revoked' | 'abandoned';
  /** Only on a public snapshot: how far the service's checks are. */
  moderationState?: 'scanning' | 'under_review' | 'published' | 'unavailable';
  /** What to say about a public snapshot that is not available. */
  statusMessage?: string;
  /** Why a link is not revoked yet, if trying again does not help by itself. */
  revokeError?: string;
  providerMissing?: boolean;
  /** What revoking does at its provider, if that differs from most. */
  revokeNote?: string;
  updatedAt: string;
}
