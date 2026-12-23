import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useId,
  useState,
} from 'react';
import { fileReference } from './fileReference';
import {
  FileHost,
  FileThread,
  OpenThread,
  OwnerSilent,
  RunningCalls,
  ThreadTitles,
  ToolFiles,
} from './hooks';
import { KeyConfig } from './keys';
import { openPullRequestClick } from './linkActions';
import { openWebUrl } from './openLink';
import { ImagePreview } from './ImagePreview';
import { InlineDiff } from './InlineDiff';
import { FileLink, Markdown } from './Markdown';
import { ReadOutput } from './ReadOutput';
import { localTimestamp } from './Timestamp';
import {
  cachedToolOutput,
  fetchToolOutput,
  needsToolOutput,
  toolOutputCacheKey,
  type ToolOutputFetcher,
} from './transcripts';
import stripAnsi from 'strip-ansi';
import { parse, Allow } from 'partial-json';
import type { Item } from './types';
import { followThreadReference } from './ThreadReference';

/** Optional override for lazy tool-output loading (defaults to daemon `tool_output` RPC). */
export const ToolOutputLoader = createContext<ToolOutputFetcher | undefined>(undefined);

function useLazyToolOutput(
  item: Item,
  active: boolean,
): {
  output: string | undefined;
  loading: boolean;
  error: string | undefined;
  retry: () => void;
} {
  const loader = useContext(ToolOutputLoader);
  const hasInline = item.tool?.output !== undefined;
  const needsFetch = !hasInline && needsToolOutput(item);
  const cacheKey = needsFetch ? toolOutputCacheKey(item) : '';
  const cached = needsFetch ? cachedToolOutput(item) : undefined;
  const [fetched, setFetched] = useState<{
    key: string;
    output?: string;
    error?: string;
  }>();
  const [attempt, setAttempt] = useState(0);

  const resolvedOutput = hasInline
    ? item.tool?.output
    : cached !== undefined
      ? cached
      : fetched?.key === cacheKey
        ? fetched.output
        : undefined;
  const error =
    resolvedOutput === undefined && fetched?.key === cacheKey ? fetched.error : undefined;
  const shouldFetch = active && needsFetch && resolvedOutput === undefined && error === undefined;

  useEffect(() => {
    if (!shouldFetch) return;
    let cancelled = false;
    void fetchToolOutput(item, loader).then(
      (output) => {
        if (!cancelled) setFetched({ key: cacheKey, output });
      },
      (err: unknown) => {
        if (!cancelled) setFetched({ key: cacheKey, error: String(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [shouldFetch, cacheKey, attempt, item, loader]);

  const retry = useCallback(() => {
    setFetched(undefined);
    setAttempt((value) => value + 1);
  }, []);

  return {
    output: resolvedOutput,
    loading: shouldFetch,
    error,
    retry,
  };
}

type Tool = NonNullable<Item['tool']>;

const basename = (path: string) => path.slice(path.lastIndexOf('/') + 1);
const str = (value: unknown) => (typeof value === 'string' ? value : '');
const parsedArgs = new WeakMap<Tool, Record<string, unknown>>();
function args(tool: Tool): Record<string, unknown> {
  let parsed = parsedArgs.get(tool);
  if (!parsed) {
    parsed = parseArgs(tool.arguments);
    parsedArgs.set(tool, parsed);
  }
  return parsed;
}

function parseArgs(value: unknown): Record<string, unknown> {
  if (typeof value === 'string') {
    try {
      value = parse(value, Allow.STR | Allow.OBJ | Allow.ARR);
    } catch {
      return { raw: value };
    }
  }
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

/**
 * What a completed `view_image` call showed the model, so its expanded line
 * can show the user the same thing. River Pilot keeps a copy beside the thread and
 * records it as the call's attachment; only that copy renders, since the
 * source file may have changed or vanished since. A record from before copies
 * were kept has a name but no copy, and says so rather than showing whatever
 * the source holds now. A failed or running call has neither.
 */
export function viewedImage(item: Item): { path?: string; name: string } | undefined {
  const tool = toolOf(item);
  if (tool.name !== 'view_image') return;
  const copy = item.attachments?.find((attachment) => attachment.mediaType.startsWith('image/'));
  const source = /^Image (\/.+) attached to the next message\.$/.exec(tool.output ?? '')?.[1];
  const name = basename(str(args(tool).path) || source || '');
  if (copy) return { path: copy.path, name: name || copy.name };
  return source ? { name } : undefined;
}

function toolOf(item: Item): Tool {
  if (item.tool) return item.tool;
  const [head, ...rest] = item.text.split('\n');
  const space = head.indexOf(' ');
  const name = space < 0 ? head : head.slice(0, space);
  let parsed: unknown;
  try {
    parsed = JSON.parse(space < 0 ? '{}' : head.slice(space + 1));
  } catch {
    parsed = { raw: head.slice(space + 1) };
  }
  return { name, arguments: parsed, output: rest.length ? rest.join('\n') : undefined };
}

const CODE_SUBJECTS = new Set([
  'bash',
  'shell',
  'search',
  'read_file',
  'edit_file',
  'write_file',
  'view_image',
]);
const READ_ONLY = new Set([
  'search',
  'read_file',
  'view_image',
  'skill_use',
  'read_thread',
  'warp_threads',
  'web_search',
]);
const READ_ONLY_COMMANDS =
  /^(rg|grep|ls|cat|head|tail|find|fd|wc|git (status|log|show|diff|branch|worktree list)|tree|sed -n)\b/;

function readOnly(tool: Tool): boolean {
  if (READ_ONLY.has(tool.name)) return true;
  return (
    (tool.name === 'bash' || tool.name === 'shell') &&
    READ_ONLY_COMMANDS.test(preview(args(tool).command).trim())
  );
}

function preview(value: unknown): string {
  if (typeof value === 'string') return value;
  if (Array.isArray(value)) return value.map(preview).join(' ');
  if (value && typeof value === 'object') {
    const first = Object.values(value as Record<string, unknown>)[0];
    return first === undefined ? '' : preview(first);
  }
  return value === undefined || value === null ? '' : String(value);
}

/** The files an `edit_file` or `write_file` call names, each once: its `path` and the paths of its `edits`. */
function editedPaths(tool: Tool): string[] {
  const a = args(tool);
  const edits = Array.isArray(a.edits) ? a.edits : [];
  const paths = [a.path, ...edits.map((edit: { path?: unknown }) => edit?.path)].map(str);
  return [...new Set(paths.filter(Boolean))];
}

/** The file a call reads, writes or views, or the files it edits. */
function namedPaths(tool: Tool): string[] {
  if (tool.name === 'edit_file') return editedPaths(tool);
  const path = ['read_file', 'write_file', 'view_image'].includes(tool.name)
    ? str(args(tool).path)
    : '';
  return path ? [path] : [];
}

/** Each replacement an `edit_file` call asks for: its own, then those of its `edits`. */
function replacements(tool: Tool): { path: string; before: string; after: string }[] {
  const a = args(tool);
  const edits: unknown[] = Array.isArray(a.edits) ? a.edits : [];
  return [a, ...edits].flatMap((edit) => {
    if (!edit || typeof edit !== 'object') return [];
    const { path, old_string: before, new_string: after } = edit as Record<string, unknown>;
    return typeof before === 'string' || typeof after === 'string'
      ? [{ path: str(path) || str(a.path), before: str(before), after: str(after) }]
      : [];
  });
}

/**
 * One search or comparison and nothing else: no `&&`, `;`, `|` or other
 * operator after it. These exit 1 to say "no match" or "they differ".
 */
const LONE_COMPARISON = /^(rg|grep|egrep|fgrep|git grep|diff|cmp|git diff)\b[^|&;<>()`$\n]*$/;

/**
 * A shell command's exit code when it is known and not zero. A lone search
 * that exits 1 found nothing and did not fail; every other non-zero exit is
 * a failure, a read-only command's included.
 */
function failedExit(item: Item): number | undefined {
  const code = item.tool?.exitCode || undefined;
  if (code !== 1) return code;
  const tool = toolOf(item);
  const shell = tool.name === 'bash' || tool.name === 'shell';
  return shell && LONE_COMPARISON.test(preview(args(tool).command).trim()) ? undefined : code;
}

/** What a run of work did, counted from its tool calls: the files it edited or wrote, its shell commands, and how many of those exited non-zero. */
export function workCounts(items: Item[]): { files: number; commands: number; failed: number } {
  const files = new Set<string>();
  let commands = 0;
  let failed = 0;
  for (const item of items) {
    if (item.kind !== 'tool') continue;
    const tool = toolOf(item);
    if (tool.name === 'bash' || tool.name === 'shell') {
      commands++;
      if (failedExit(item) !== undefined) failed++;
    } else if (tool.name === 'edit_file' || tool.name === 'write_file')
      for (const path of editedPaths(tool)) files.add(path);
  }
  return { files: files.size, commands, failed };
}

function subject(
  tool: Tool,
  state?: Item['state'],
): { verb: string; object: string; detail: string } {
  const a = args(tool);
  const active = state === 'running' || state === 'pending';
  const tense = (present: string, past: string) => (active ? present : past);
  switch (tool.name) {
    case 'bash':
    case 'shell': {
      const command = preview(a.command).trim().replace(/\s+/g, ' ');
      return {
        verb: tense('Running', 'Ran'),
        object: command.slice(0, 90),
        detail: preview(a.command),
      };
    }
    case 'search':
      return {
        verb: tense('Searching', 'Searched'),
        object: str(a.query),
        detail: preview(a.paths),
      };
    case 'open_page':
      return {
        verb: tense('Reading', 'Read'),
        object: str(a.url),
        detail: str(a.pattern),
      };
    case 'web_search':
      return {
        verb: tense('Searching the web for', 'Searched the web for'),
        object: str(a.query),
        detail: a.type && a.type !== 'search' ? str(a.type) : '',
      };
    case 'code_execution':
      return {
        verb: tense('Running code', 'Ran code'),
        object: '',
        detail: str(a.code),
      };
    case 'read_file': {
      const path = str(a.path);
      const range =
        a.offset || a.limit
          ? ` L${Number(a.offset ?? 1)}–${Number(a.offset ?? 1) + Number(a.limit ?? 0)}`
          : '';
      return { verb: tense('Reading', 'Read'), object: basename(path) + range, detail: path };
    }
    case 'edit_file': {
      const paths = editedPaths(tool);
      return {
        verb: tense('Editing', 'Edited'),
        object: paths.length > 1 ? `${paths.length} files` : basename(paths[0] ?? ''),
        detail: paths.join('\n'),
      };
    }
    case 'write_file':
      return {
        verb: tense('Writing', 'Wrote'),
        object: basename(str(a.path)),
        detail: str(a.path),
      };
    case 'view_image':
      return {
        verb: tense('Reading', 'Read'),
        object: basename(str(a.path)),
        detail: str(a.path),
      };
    case 'skill_use':
      return { verb: tense('Loading skill', 'Loaded skill'), object: str(a.name), detail: '' };
    case 'read_thread':
      return { verb: tense('Reading', 'Read'), object: 'thread record', detail: '' };
    case 'warp_threads':
      return { verb: tense('Listing', 'Listed'), object: 'warp threads', detail: '' };
    case 'create_plan':
      return {
        verb: tense('Planning', 'Planned'),
        object: str(a.name) || 'implementation',
        detail: str(a.overview),
      };
    case 'create_brief':
      return {
        verb: tense('Writing', 'Wrote'),
        object: str(a.title) || 'brief',
        detail: str(a.summary),
      };
    case 'update_brief':
      return { verb: tense('Revising', 'Revised'), object: str(a.title) || 'brief', detail: '' };
    case 'read_brief':
      return { verb: tense('Reading', 'Read'), object: a.id ? 'brief' : 'briefs', detail: '' };
    case 'delegate':
      return {
        verb: tense('Delegating', 'Delegated'),
        object: str(a.title) || 'plan',
        detail: a.relationship === 'child' ? 'Child thread' : 'Top-level thread',
      };
    case 'update_plan':
      return {
        verb: tense('Updating', 'Updated'),
        object: str(a.name) || 'plan',
        detail: str(a.overview),
      };
    case 'record_milestone':
      return { verb: tense('Recording', 'Recorded'), object: str(a.title) || 'result', detail: '' };
    case 'attach_pr':
      return { verb: tense('Attaching', 'Attached'), object: str(a.url) || 'PR', detail: '' };
    case 'detach_pr':
      return { verb: tense('Detaching', 'Detached'), object: str(a.url) || 'PR', detail: '' };
    case 'pr_status':
      return { verb: tense('Checking', 'Checked'), object: prName(a.url), detail: str(a.url) };
    case 'watch_pr':
      return { verb: tense('Watching', 'Watched'), object: prName(a.url), detail: str(a.url) };
    case 'pr_check_log':
      return {
        verb: tense('Reading log', 'Read log'),
        object: str(a.check) || prName(a.url),
        detail: str(a.url),
      };
    case 'merge_pr':
      return { verb: tense('Merging', 'Merged'), object: prName(a.url), detail: str(a.url) };
    case 'commit':
      return {
        verb: tense('Committing', 'Committed'),
        object: str(a.message).split('\n')[0],
        detail: '',
      };
    case 'warp': {
      const labels: Record<string, string> = {
        list: 'List warps',
        create: 'Create warp',
        dissolve: 'Dissolve warp',
        assign: 'Move thread',
        spawn: 'Start thread',
        send: 'Send to thread',
        wait: 'Wait for threads',
        finish: 'Accept thread result',
        report: 'Report to thread',
      };
      if (waitTargets(tool).length)
        return { verb: tense('Waiting on', 'Waited on'), object: '', detail: '' };
      return {
        verb: labels[str(a.op)] || 'Manage warp',
        object: str(a.op === 'spawn' ? a.title : a.op === 'create' ? a.name : undefined),
        detail: str(a.cwd),
      };
    }
    case 'ask_question': {
      const questions = Array.isArray(a.questions)
        ? a.questions.map((question: { question?: unknown }) => str(question?.question))
        : [];
      return {
        verb: 'Ask',
        object:
          questions.length > 1
            ? `${questions.length} questions`
            : (questions[0] ?? str(a.question)),
        detail: questions.join('\n'),
      };
    }
    case 'scratchpad':
      return {
        verb: tense('Updating scratchpad', 'Updated scratchpad'),
        object: '',
        detail: str(a.text),
      };
    case 'sleep_thread':
      return { verb: 'Set reminder', object: str(a.reminder), detail: str(a.until) };
    case 'wake_thread':
      return { verb: 'Cancel reminder', object: '', detail: '' };
    case 'read_activity':
      return {
        verb: tense('Reading activity', 'Read activity'),
        object: '',
        detail: [str(a.from), str(a.to)].filter(Boolean).join(' – '),
      };
    case 'read_providers':
      return {
        verb:
          a.view === 'models'
            ? tense('Reading available models', 'Read available models')
            : tense('Reading usage limits', 'Read usage limits'),
        object: '',
        detail: '',
      };
    case 'create_worktree':
      return {
        verb: 'Create worktree',
        object: str(a.branch) || basename(str(a.destination)),
        detail: str(a.destination),
      };
    case 'switch_workspace':
      return { verb: 'Switch workspace', object: basename(str(a.cwd)), detail: str(a.cwd) };
    case 'worktrees':
      return { verb: 'List worktrees', object: '', detail: '' };
    case 'ui': {
      const labels: Record<string, string> = {
        open_document: 'Open document',
        set_placement: 'Move thread',
        set_hold: 'Change hold',
        set_waiting: 'Set what it waits for',
        set_title: 'Rename thread',
      };
      return {
        verb: labels[str(a.action)] || 'Adjust UI',
        object:
          str(a.title) ||
          basename(str(a.document)) ||
          str(a.placement) ||
          str(a.hold) ||
          str(a.waiting_for),
        detail: str(a.document),
      };
    }
    default:
      return { verb: tool.name || 'Tool call', object: '', detail: '' };
  }
}

function prName(url: unknown): string {
  const number = str(url).match(/\/pull\/(\d+)/)?.[1];
  return number ? `PR #${number}` : 'PR';
}

/** The arguments of an `edit_file` call that its diff shows. */
const DIFFED = new Set(['path', 'old_string', 'new_string', 'edits']);

/** Replacements rendered as inline diffs for `edit_file` and `update_brief`. */
function diffedEdits(tool: Tool): { path: string; before: string; after: string }[] {
  if (tool.name !== 'edit_file' && tool.name !== 'update_brief') return [];
  return replacements(tool);
}

function fields(tool: Tool): [string, string][] {
  const hasBriefDiff = tool.name === 'update_brief' && diffedEdits(tool).length > 0;
  return Object.entries(args(tool))
    .filter(
      ([key]) =>
        (tool.name !== 'edit_file' || !DIFFED.has(key)) && (!hasBriefDiff || key !== 'edits'),
    )
    .filter(([, value]) => value !== undefined && value !== null && value !== '')
    .map(([key, value]) => [
      key,
      typeof value === 'string' ? value : JSON.stringify(value, null, 2),
    ]);
}

function commandTitle(tool: Tool, running: boolean): string {
  const a = args(tool);
  const line = preview(a.command).trim().replace(/\s+/g, ' ');
  return (
    str(a.description).trim() ||
    line.slice(0, 90) ||
    (running ? 'Generating command…' : 'Command unavailable')
  );
}

/** The threads a `warp` wait names, each once. */
function waitTargets(tool: Tool): string[] {
  const a = args(tool);
  if (tool.name !== 'warp' || a.op !== 'wait' || !Array.isArray(a.threads)) return [];
  return [...new Set(a.threads.filter((id): id is string => typeof id === 'string' && !!id))];
}

/**
 * The heading a tool call's row shows in the transcript: what it does and to
 * what. A command's heading is its description or its command line, with no
 * verb. `titles` names the threads a wait waits on.
 */
export function toolHeading(
  item: Item,
  titles: Record<string, string>,
): { verb: string; object: string } {
  const tool = toolOf(item);
  const running = item.state === 'running' || item.state === 'pending';
  if (tool.name === 'bash' || tool.name === 'shell')
    return { verb: '', object: commandTitle(tool, running) };
  const { verb, object } = subject(tool, item.state);
  const targets = waitTargets(tool);
  if (targets.length)
    return { verb, object: targets.map((id) => titles[id] || 'Unavailable thread').join(', ') };
  return { verb, object };
}

/** One line naming what a tool call does. */
export function toolLabel(item: Item, titles: Record<string, string>): string {
  const { verb, object } = toolHeading(item, titles);
  return [verb, object].filter(Boolean).join(' ');
}

/** The time, refreshed each second while `active` and the open thread's host answers. */
export function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  const silent = useContext(OwnerSilent);
  const ticking = active && !silent;
  useEffect(() => {
    if (!ticking) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [ticking]);
  return now;
}

export function duration(items: Item[], now: number): string {
  const intervals = items.flatMap((item) => {
    const start = Date.parse(item.at ?? '');
    const active = item.state === 'running' || item.state === 'pending';
    const end = item.doneAt ? Date.parse(item.doneAt) : active ? Math.max(start, now) : NaN;
    return Number.isFinite(start) && Number.isFinite(end) && end >= start ? [end - start] : [];
  });
  return intervals.length
    ? formatDuration(intervals.reduce((total, value) => total + value, 0))
    : '';
}

export function formatDuration(milliseconds: number): string {
  const seconds = Math.floor(milliseconds / 1000);
  if (seconds < 1) return '';
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m${seconds % 60 ? `${seconds % 60}s` : ''}`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h${minutes % 60 ? `${minutes % 60}m` : ''}`;
  return `${Math.floor(hours / 24)}d${hours % 24 ? `${hours % 24}h` : ''}`;
}

function Elapsed({ items }: { items: Item[] }) {
  const active = items.some((item) => item.state === 'running' || item.state === 'pending');
  const now = useNow(active);
  const elapsed = duration(items, now);
  if (!elapsed) return null;
  return (
    <span className="trace-time" title="Elapsed time">
      {elapsed}
    </span>
  );
}

const PREVIEW_LINES = 4;

/** Programs a shell command runs, in order, for the run header. */
export function programs(command: string): string[] {
  const seen: string[] = [];
  const lines: string[] = [];
  let terminator: string | undefined;
  for (const line of command.split('\n')) {
    if (terminator) {
      if (line.trim() === terminator) terminator = undefined;
      continue;
    }
    lines.push(line);
    terminator = line.match(/<<-?\s*['"]?(\w+)['"]?/)?.[1];
  }
  for (const segment of lines.join('\n').split(/\s*(?:\|\|?|&&|;|\n)\s*/)) {
    const words = segment.trim().split(/\s+/);
    let index = 0;
    while (index < words.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(words[index])) index++;
    const program = words[index]?.replace(/^\(+/, '');
    if (program && !/^[<>'"`$-]/.test(program) && !seen.includes(program)) seen.push(program);
  }
  return seen;
}

/** Stops one running tool call; the turn continues. */
function CallStop({ item, label }: { item: Item; label: string }) {
  const calls = useContext(RunningCalls);
  const [stopping, setStopping] = useState(false);
  if (!calls?.running.has(item.id)) return null;
  return (
    <button
      type="button"
      className="call-stop"
      aria-label={`Stop ${label}`}
      title="Stop this tool call"
      disabled={stopping}
      onClick={(event) => {
        event.preventDefault();
        event.stopPropagation();
        setStopping(true);
        void calls.stop(item.id).catch(() => setStopping(false));
      }}
    >
      <svg viewBox="0 0 12 12" width="10" height="10" aria-hidden="true">
        <rect x="2" y="2" width="8" height="8" rx="1.5" fill="currentColor" />
      </svg>
    </button>
  );
}

export function RunBlock({ item }: { item: Item }) {
  const tool = toolOf(item);
  const [open, setOpen] = useState(false);
  const lazy = useLazyToolOutput(item, true);
  const a = args(tool);
  const command = preview(a.command);
  const running = item.state === 'running' || item.state === 'pending';
  const description = str(a.description).trim();
  const line = command.trim().replace(/\s+/g, ' ');
  const title = commandTitle(tool, running);
  const folder = str(a.cwd) || str(a.workdir);
  const used = programs(command);
  const rawOutput = lazy.output ?? tool.output;
  const output = stripAnsi(rawOutput ?? '').trimEnd();
  const lines = output ? output.split('\n') : [];
  const tail = lines.slice(-PREVIEW_LINES).join('\n');
  const exit = failedExit(item);
  return (
    <div
      className={`trace run-block ${open ? 'open' : ''}`}
      aria-busy={running || lazy.loading}
      data-call-id={item.id}
      data-described={!!description || undefined}
    >
      <button
        type="button"
        className="run-header"
        title={localTimestamp(item.at)}
        aria-expanded={open}
        onClick={() => {
          setOpen(!open);
        }}
      >
        <span className="run-icon" aria-hidden="true">
          ›_
        </span>
        <span className={`run-title${running ? ' shimmer' : ''}`}>{title}</span>
        {exit !== undefined && <span className="run-exit">exit {exit}</span>}
        {used.length > 0 && (
          <span className="run-programs">
            {used.slice(0, 5).join(', ')}
            {used.length > 5 ? ` +${used.length - 5}` : ''}
          </span>
        )}
        {folder && (
          <span className="run-folder" title={folder}>
            in {basename(folder.replace(/\/+$/, ''))}
          </span>
        )}
        {!readOnly(tool) && <Elapsed items={[item]} />}
      </button>
      <CallStop item={item} label={title} />
      {!open && description && line && <code className="run-line">{line.slice(0, 200)}</code>}
      {open && command && <pre className="run-command">{command}</pre>}
      {lazy.loading ? (
        <pre className={`run-output ${open ? '' : 'preview'} muted`} role="status">
          Loading output…
        </pre>
      ) : lazy.error ? (
        <div className="run-output preview muted" role="status">
          <span>Output unavailable.</span>{' '}
          <button type="button" className="text-button" onClick={lazy.retry}>
            Retry
          </button>
        </div>
      ) : (
        (open ? output : tail) && (
          <pre className={`run-output ${open ? '' : 'preview'}`}>{open ? output : tail}</pre>
        )
      )}
    </div>
  );
}

/** A path a tool call names: a link that opens the file, or plain code where the transcript opens none. */
function PathLink({ path, children }: { path: string; children: ReactNode }) {
  const files = useContext(ToolFiles);
  if (!files || !fileReference(path)) return <code title={path}>{children}</code>;
  return (
    <FileLink path={path} cwd={files.cwd} openDocument={files.open}>
      {children}
    </FileLink>
  );
}

/** The copy of what a `view_image` call showed the model, or a note that none was kept. */
function CapturedImage({ item }: { item: Item }) {
  const host = useContext(FileHost);
  const image = viewedImage(item);
  if (!image) return null;
  return (
    <div className="tool-image">
      {image.path ? (
        /* ImagePreview takes a URI reference; the record holds a raw path. */
        <ImagePreview
          src={image.path.split('/').map(encodeURIComponent).join('/')}
          alt={image.name}
          host={host}
        />
      ) : (
        <span className="muted image-unavailable" role="note">
          No copy of {image.name} was kept when it was viewed.
        </span>
      )}
    </div>
  );
}

export function ToolLine({
  item,
  nested,
  reveal = false,
}: {
  item: Item;
  nested?: boolean;
  /** Open the line's details, as its group does for an edit when the group opens. */
  reveal?: boolean;
}) {
  const [expanded, setExpanded] = useState(reveal);
  const [revealed, setRevealed] = useState(reveal);
  if (reveal !== revealed) {
    setRevealed(reveal);
    setExpanded(reveal);
  }
  const titles = useContext(ThreadTitles);
  const openThread = useContext(OpenThread);
  const tool = toolOf(item);
  const isShell = !nested && (tool.name === 'bash' || tool.name === 'shell');
  const initialUrl = isShell ? '' : prUrl(tool);
  const lazy = useLazyToolOutput(item, !isShell && !initialUrl && expanded);
  const resolvedTool =
    lazy.output !== undefined && tool.output === undefined
      ? { ...tool, output: lazy.output }
      : tool;
  const resolvedItem =
    lazy.output !== undefined && item.tool && item.tool.output === undefined
      ? { ...item, tool: { ...item.tool, output: lazy.output } }
      : item;
  const url = isShell ? '' : initialUrl || prUrl(resolvedTool);
  const targets = waitTargets(tool);
  if (isShell) return <RunBlock item={item} />;
  if (url) {
    return (
      <PrToolLine
        item={resolvedItem}
        tool={resolvedTool}
        url={url}
        nested={nested}
        defaultOpen={!initialUrl && expanded}
      />
    );
  }
  const { verb, object, detail } = subject(tool, item.state);
  const running = item.state === 'running' || item.state === 'pending';
  const paths = namedPaths(tool);
  return (
    <details
      className={`trace tool-line ${nested ? 'nested' : ''}`}
      open={expanded}
      onToggle={(event) => setExpanded(event.currentTarget.open)}
      aria-busy={running || lazy.loading}
      data-call-id={item.id}
    >
      <summary title={localTimestamp(item.at)}>
        <strong>
          <span className={running ? 'shimmer' : undefined}>{verb}</span>
        </strong>
        {targets.map((id) => (
          <button
            key={id}
            type="button"
            className="message-reference"
            disabled={!titles[id] || !openThread}
            title={titles[id] ? `Open ${titles[id]}` : `Unavailable thread: ${id}`}
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              followThreadReference(() => openThread?.(id));
            }}
          >
            {titles[id] || 'Unavailable thread'}
          </button>
        ))}
        {paths.map((path) => (
          <PathLink key={path} path={path}>
            {paths.length === 1 ? object : basename(path)}
          </PathLink>
        ))}
        {object &&
          !paths.length &&
          (CODE_SUBJECTS.has(tool.name) ? (
            <code title={detail || undefined}>{object}</code>
          ) : (
            <span className="tool-subject" title={[object, detail].filter(Boolean).join('\n')}>
              {object}
            </span>
          ))}
        {!readOnly(tool) && <Elapsed items={[item]} />}
        <CallStop item={item} label={[verb, object].filter(Boolean).join(' ')} />
      </summary>
      <ToolBody
        tool={resolvedTool}
        highlight={expanded}
        outputLoading={lazy.loading}
        outputError={lazy.error}
        onRetryOutput={lazy.retry}
      />
      {expanded && <CapturedImage item={resolvedItem} />}
    </details>
  );
}

function prUrl(tool: Tool): string {
  if (
    !['attach_pr', 'detach_pr', 'pr_status', 'watch_pr', 'pr_check_log', 'merge_pr'].includes(
      tool.name,
    )
  )
    return '';
  let value = str(args(tool).url) || str(tool.prUrl);
  if (!value && tool.output) {
    try {
      const output = JSON.parse(tool.output);
      value = str(output?.pr?.url) || str(output?.url);
    } catch {
      return '';
    }
  }
  try {
    const url = new URL(value);
    return /^https?:$/.test(url.protocol) && /^\/[^/]+\/[^/]+\/pull\/\d+\/?$/.test(url.pathname)
      ? url.href
      : '';
  } catch {
    return '';
  }
}

function PrToolLine({
  item,
  tool,
  url,
  nested,
  defaultOpen = false,
}: {
  item: Item;
  tool: Tool;
  url: string;
  nested?: boolean;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const [error, setError] = useState('');
  const lazy = useLazyToolOutput(item, open);
  const resolvedTool =
    lazy.output !== undefined && tool.output === undefined
      ? { ...tool, output: lazy.output }
      : tool;
  const thread = useContext(FileThread);
  const prDefaultBrowser = useContext(KeyConfig).prLinks?.defaultBrowser === true;
  const bodyId = useId();
  const { verb } = subject(tool, item.state);
  const check = tool.name === 'pr_check_log' ? str(args(tool).check) : '';
  const name = prName(url);
  const running = item.state === 'running' || item.state === 'pending';
  return (
    <div
      className={`trace tool-line pr-tool-line ${nested ? 'nested' : ''}`}
      aria-busy={running || lazy.loading}
      data-call-id={item.id}
    >
      <div className="pr-tool-header">
        <button
          type="button"
          className="pr-tool-toggle"
          title={localTimestamp(item.at)}
          aria-label={`${verb} ${name}${check ? ` · ${check}` : ''} details`}
          aria-expanded={open}
          aria-controls={bodyId}
          onClick={() => {
            setOpen(!open);
          }}
        >
          <span className={running ? 'shimmer' : undefined}>{verb}</span>
        </button>
        <span className="tool-subject">
          <a
            className="pr-tool-link"
            href={url}
            rel="noopener noreferrer"
            title={url}
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              setError('');
              if (openPullRequestClick(url, thread ?? item.threadId, event, prDefaultBrowser))
                return;
              void openWebUrl(url).catch((error: unknown) =>
                setError(`Could not open ${name}: ${String(error)}`),
              );
            }}
          >
            {name}
          </a>
        </span>
        {check && (
          <span className="tool-subject" title={check}>
            {check}
          </span>
        )}
        <Elapsed items={[item]} />
        <CallStop item={item} label={`${verb} ${name}`} />
      </div>
      {error && <div role="alert">{error}</div>}
      <div id={bodyId} hidden={!open}>
        <ToolBody
          tool={resolvedTool}
          outputLoading={lazy.loading}
          outputError={lazy.error}
          onRetryOutput={lazy.retry}
        />
      </div>
    </div>
  );
}

function ToolBody({
  tool,
  highlight = false,
  outputLoading = false,
  outputError,
  onRetryOutput,
}: {
  tool: Tool;
  highlight?: boolean;
  outputLoading?: boolean;
  outputError?: string;
  onRetryOutput?: () => void;
}) {
  return (
    <div className="trace-body">
      {highlight &&
        diffedEdits(tool).map((edit, index) => (
          <InlineDiff
            key={index}
            before={edit.before}
            after={edit.after}
            label={edit.path ? <PathLink path={edit.path}>{edit.path}</PathLink> : undefined}
          />
        ))}
      {fields(tool).map(([key, value]) => (
        <div key={key} className="trace-field">
          <span>{key}</span>
          <pre>{value}</pre>
        </div>
      ))}
      {outputLoading ? (
        <div className="trace-field">
          <span>output</span>
          <p className="muted" role="status">
            Loading output…
          </p>
        </div>
      ) : outputError ? (
        <div className="trace-field">
          <span>output</span>
          <p className="muted" role="status">
            Output unavailable.{' '}
            {onRetryOutput && (
              <button type="button" className="text-button" onClick={onRetryOutput}>
                Retry
              </button>
            )}
          </p>
        </div>
      ) : (
        tool.output !== undefined && (
          <div className="trace-field">
            <span>output</span>
            {tool.name === 'read_file' && highlight ? (
              <ReadOutput path={str(args(tool).path)} text={stripAnsi(tool.output)} />
            ) : (
              <pre>{stripAnsi(tool.output)}</pre>
            )}
          </div>
        )
      )}
    </div>
  );
}

export function ToolGroup({ items, continuing = false }: { items: Item[]; continuing?: boolean }) {
  const running =
    continuing || items.some((item) => item.state === 'running' || item.state === 'pending');
  const files = new Set(
    items.map((item) => {
      const tool = toolOf(item);
      const path = str(args(tool).path);
      return path || subject(tool).object;
    }),
  );
  const label =
    files.size === 1
      ? basename([...files][0])
      : `${files.size} ${files.size === 1 ? 'path' : 'paths'}`;
  return (
    <details className="trace tool-group" aria-busy={running}>
      <summary title={localTimestamp(items[0]?.at)}>
        <strong>
          <span className={running ? 'shimmer' : undefined}>
            {running ? 'Exploring' : 'Explored'}
          </span>
        </strong>
        <code>{label}</code>
      </summary>
      <div className="trace-body">
        {items.map((item) => (
          <ToolLine key={item.id} item={item} nested />
        ))}
      </div>
    </details>
  );
}

/** Edits in a row, open with their diffs: the user opened the work to see them. */
export function EditGroup({ items, continuing = false }: { items: Item[]; continuing?: boolean }) {
  const [open, setOpen] = useState(true);
  const current = items.findLast((item) => item.state === 'running' || item.state === 'pending');
  const live = continuing || current !== undefined;
  const path = current ? (editedPaths(toolOf(current))[0] ?? '') : '';
  const files = new Set(items.flatMap((item) => editedPaths(toolOf(item))));
  return (
    <details
      className="trace tool-group edit-group"
      aria-busy={live}
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary title={localTimestamp(items[0]?.at)}>
        <strong>
          <span className={live ? 'shimmer' : undefined}>{live ? 'Editing' : 'Edited'}</span>
        </strong>
        {current ? (
          <code className="edit-filename" title={path}>
            {basename(path)}
          </code>
        ) : (
          <code>
            {files.size} {files.size === 1 ? 'file' : 'files'}
          </code>
        )}
        <Elapsed items={items} />
      </summary>
      <div className="trace-body">
        {items.map((item) => (
          <ToolLine
            key={item.id}
            item={item}
            nested
            reveal={open && toolOf(item).name === 'edit_file'}
          />
        ))}
      </div>
    </details>
  );
}

export function Reasoning({ items }: { items: Item[] }) {
  const [open, setOpen] = useState(false);
  const running = items.some((item) => item.state === 'running' || item.state === 'pending');
  const summaries = items.filter((item) => item.text.trim());
  const header = (
    <>
      <strong>
        <span className={running ? 'shimmer' : undefined}>{running ? 'Thinking' : 'Thought'}</span>
      </strong>
      <Elapsed items={items} />
    </>
  );
  return (
    <details
      className="trace reasoning-trace"
      aria-busy={running}
      open={open}
      onToggle={(event) => {
        setOpen(event.currentTarget.open);
      }}
    >
      <summary title={localTimestamp(items[0]?.at)}>{header}</summary>
      {open && (
        <div className="reasoning-text markdown">
          {summaries.length ? (
            summaries.map((item) => <Markdown key={item.id} text={item.text} at={item.at} />)
          ) : running ? (
            <span className="reasoning-dots" role="status" aria-label="Thinking">
              <span aria-hidden="true" />
              <span aria-hidden="true" />
              <span aria-hidden="true" />
            </span>
          ) : (
            <p>Reasoning hidden by provider.</p>
          )}
        </div>
      )}
    </details>
  );
}

type TraceGroup =
  | { kind: 'exploration'; items: Item[] }
  | { kind: 'edits'; items: Item[] }
  | { kind: 'thoughts'; items: Item[] };

export function groupTrace(items: Item[]): (Item | TraceGroup)[] {
  const out: (Item | TraceGroup)[] = [];
  for (const item of items) {
    if (item.kind === 'assistant' && !item.text.trim()) continue;
    const tool = item.kind === 'tool' ? toolOf(item) : undefined;
    const kind =
      item.kind === 'reasoning'
        ? 'thoughts'
        : tool && (tool.name === 'edit_file' || tool.name === 'write_file')
          ? 'edits'
          : tool && readOnly(tool)
            ? 'exploration'
            : undefined;
    if (!kind) {
      out.push(item);
      continue;
    }
    const previous = out.at(-1);
    if (previous?.kind === kind) previous.items.push(item);
    else out.push({ kind, items: [item] });
  }
  return out.flatMap((entry) =>
    entry.kind === 'exploration' && entry.items.length === 1 ? entry.items : [entry],
  );
}
