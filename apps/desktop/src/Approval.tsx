import { useContext, useEffect, useRef, useState } from 'react';
import { Actions } from './hooks';
import { InlineDiff } from './InlineDiff';
import { focusElsewhereInPane } from './splitView';
import type { Item } from './types';
import { midDraft } from './waiting';

/** What an approval asks the user to allow. */
export type ApprovalAsk =
  | { kind: 'command'; command: string; description: string; folder: string }
  | { kind: 'edit'; edits: { path: string; before: string; after: string }[] }
  | { kind: 'tool'; name: string; fields: [string, string][] }
  /** A request that names no tool. */
  | { kind: 'text'; text: string };

const str = (value: unknown) => (typeof value === 'string' ? value : '');

function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

/**
 * The tool call an approval is for. The host writes it into the item's text
 * as the tool's name on one line and its arguments as JSON below; a host that
 * sets `tool` on the item is read from there instead.
 */
function requested(item: Item): { name: string; args: Record<string, unknown> } | undefined {
  if (item.tool) {
    const given = item.tool.arguments;
    const args = record(typeof given === 'string' ? decode(given) : given);
    return args && { name: item.tool.name, args };
  }
  const end = item.text.indexOf('\n');
  if (end < 1) return undefined;
  const args = record(decode(item.text.slice(end + 1)));
  return args && { name: item.text.slice(0, end), args };
}

function decode(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

export function approvalAsk(item: Item): ApprovalAsk {
  const call = requested(item);
  if (!call) return { kind: 'text', text: item.text };
  const { name, args } = call;
  if (name === 'bash' || name === 'shell')
    return {
      kind: 'command',
      command: str(args.command),
      description: str(args.description).trim(),
      folder: str(args.cwd) || str(args.workdir),
    };
  if (name === 'write_file')
    return {
      kind: 'edit',
      edits: [{ path: str(args.path), before: '', after: str(args.content) }],
    };
  if (name === 'edit_file') {
    const more: unknown[] = Array.isArray(args.edits) ? args.edits : [];
    const edits = [args, ...more].flatMap((value) => {
      const edit = record(value);
      return edit && (typeof edit.old_string === 'string' || typeof edit.new_string === 'string')
        ? [
            {
              path: str(edit.path) || str(args.path),
              before: str(edit.old_string),
              after: str(edit.new_string),
            },
          ]
        : [];
    });
    if (edits.length) return { kind: 'edit', edits };
  }
  return {
    kind: 'tool',
    name: name.replaceAll('_', ' '),
    fields: Object.entries(args)
      .filter(([, value]) => value !== undefined && value !== null && value !== '')
      .map(([key, value]) => [
        key,
        typeof value === 'string' ? value : JSON.stringify(value, null, 2),
      ]),
  };
}

/** What the header says is being asked for. */
function title(ask: ApprovalAsk): string {
  if (ask.kind === 'command') return 'Approval needed · run a command';
  if (ask.kind === 'edit')
    return ask.edits.some((edit) => edit.before)
      ? 'Approval needed · edit a file'
      : 'Approval needed · write a file';
  if (ask.kind === 'tool') return `Approval needed · ${ask.name}`;
  return 'Approval needed';
}

/** The daemon capability that allows a request's rule for the rest of its thread. */
export const APPROVE_FOR_THREAD = 'approve_for_thread';

/**
 * What the user reads for each rule that holds a call: why the approval is asked (for some
 * rules, depending on what is asked), what allowing it for the thread is called, and what a
 * thread that holds it does.
 */
const RULES: Record<
  string,
  { why: string | ((ask: ApprovalAsk) => string); always?: string; holds?: string }
> = {
  edits: {
    why: 'Settings ask before every file edit.',
    always: 'Always allow edits in this thread',
    holds: 'This thread edits files without asking.',
  },
  shell: {
    why: 'Settings ask before every shell command.',
    always: 'Always allow commands in this thread',
    holds: 'This thread runs commands without asking.',
  },
  restricted_edit: {
    why: (ask) =>
      ask.kind === 'edit'
        ? 'Writing inside .git, to River Pilot configuration, data, state, or credential directories, or to a path that cannot be checked safely always requires confirmation.'
        : 'Opening a workspace inside .git, River Pilot configuration, data, state, or credential directories, or at a path that cannot be checked safely always requires confirmation.',
  },
  external: {
    why: (ask) =>
      ask.kind === 'edit'
        ? 'Writing outside the workspace and thread scratch directory requires confirmation while approvals are on.'
        : 'Committing, creating worktrees, merging pull requests, or opening workspaces outside this repository requires confirmation while approvals are on.',
  },
  remote_spawn: {
    why: 'Spawning a thread on another host requires confirmation while shell approvals are on.',
  },
  sensitive_read: {
    why: 'Reading outside the workspace or in sensitive directories requires confirmation while approvals are on.',
  },
  simulator_device: {
    why: 'First time an agent accesses this simulator. Allowing grants this device across sessions.',
  },
  simulator_action: {
    why: 'Installing apps, launching apps, or opening URLs on a simulator requires permission.',
    always: 'Always allow simulator app/URL actions in this thread',
    holds: 'This thread installs/launches apps and opens URLs on simulators without asking.',
  },
};

/** A rule this window knows; a newer daemon's unknown rule shows nothing. */
const ruleOf = (item: Item) =>
  item.request?.reason !== undefined && Object.hasOwn(RULES, item.request.reason)
    ? RULES[item.request.reason]
    : undefined;

/** One line for each rule a thread holds, for where the thread is described. */
export const grantLines = (allowed: string[] = []) =>
  allowed.flatMap((rule) => (Object.hasOwn(RULES, rule) && RULES[rule].holds) || []);

type Choice = 'once' | 'thread' | 'declined';
const CHOSEN: Record<Choice, string> = {
  once: 'Allowed once',
  thread: 'Allowed for this thread',
  declined: 'Declined',
};

/** One line naming a request, for the row an answered approval leaves behind. */
function summary(ask: ApprovalAsk): string {
  if (ask.kind === 'command') return ask.command.trim().split('\n')[0];
  if (ask.kind === 'edit') return [...new Set(ask.edits.map((edit) => edit.path))].join(', ');
  if (ask.kind === 'tool') return ask.name;
  return ask.text.split('\n')[0];
}

function Asked({ ask }: { ask: ApprovalAsk }) {
  if (ask.kind === 'command')
    return (
      <div className="approval-command">
        {ask.description && <p className="approval-description">{ask.description}</p>}
        <pre>
          <span className="approval-prompt" aria-hidden="true">
            ${' '}
          </span>
          {ask.command}
        </pre>
        {ask.folder && (
          <p className="approval-folder" title={ask.folder}>
            in {ask.folder}
          </p>
        )}
      </div>
    );
  if (ask.kind === 'edit')
    return (
      <div className="approval-edits">
        {ask.edits.map((edit, index) => (
          <InlineDiff
            key={index}
            before={edit.before}
            after={edit.after}
            label={edit.path && <code>{edit.path}</code>}
            limit={12}
          />
        ))}
      </div>
    );
  if (ask.kind === 'tool')
    return (
      <dl className="approval-fields">
        {ask.fields.map(([key, value]) => (
          <div key={key}>
            <dt>{key}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
    );
  return <p className="approval-text">{ask.text}</p>;
}

/**
 * The approvals a thread waits on, above the composer, which stays: a waiting
 * thread still takes a message. One is open at a time, the oldest first, so
 * Return answers the one on screen. A choice shows on the frame it is made; if
 * the host refuses it, the request opens again.
 */
export function ApprovalPanel({
  threadId,
  items,
  fail,
  takeFocus = true,
  forThread = false,
}: {
  threadId: string;
  /** The thread's pending approvals, oldest first. */
  items: Item[];
  fail(error: unknown): void;
  /** Whether the thread's daemon can allow a rule for the rest of the thread. */
  forThread?: boolean;
  /** Whether the open approval may take keyboard focus: not in a split's unfocused pane. */
  takeFocus?: boolean;
}) {
  const actions = useContext(Actions);
  const [choices, setChoices] = useState<Record<string, Choice>>({});
  const allow = useRef<HTMLButtonElement>(null);
  const open = items.find((item) => !(item.id in choices));
  const answered = items.filter((item) => item.id in choices);
  const waiting = items.length - answered.length - 1;
  const openId = open?.id;
  useEffect(() => {
    const button = allow.current;
    // A draft in progress keeps the keyboard: Return there must not allow anything.
    // Checked at each move, not once, since a refused choice reopens a request
    // after the user may have started typing.
    if (!openId || !takeFocus || midDraft() || !button || focusElsewhereInPane(button)) return;
    button.focus({ preventScroll: true });
  }, [openId, takeFocus]);

  function respond(item: Item, choice: Choice) {
    setChoices((current) => ({ ...current, [item.id]: choice }));
    actions
      .act({
        action: 'approve',
        id: threadId,
        request: item.request?.id ?? item.id,
        allow: choice !== 'declined',
        answers: {},
        ...(choice === 'thread' && { for_thread: true as const }),
      })
      .catch((error: unknown) => {
        setChoices((current) =>
          Object.fromEntries(Object.entries(current).filter(([id]) => id !== item.id)),
        );
        fail(error);
      });
  }

  const ask = open && approvalAsk(open);
  const rule = open && ruleOf(open);
  return (
    <section className="approval-panel" aria-label="Pending approvals">
      {answered.map((item) => (
        <p key={item.id} className="approval-answered">
          <span>{CHOSEN[choices[item.id]]}</span>
          <code>{summary(approvalAsk(item))}</code>
        </p>
      ))}
      {open && ask && (
        <div className="approval-card" data-approval={open.id}>
          <h2 className="approval-heading">
            <span className="approval-indicator" aria-hidden="true" />
            {title(ask)}
          </h2>
          <Asked ask={ask} />
          {rule && (
            <p className="approval-reason">
              {typeof rule.why === 'function' ? rule.why(ask) : rule.why}
            </p>
          )}
          <div className="approval-actions">
            <button
              ref={allow}
              type="button"
              className="primary"
              // Only a fresh Return allows: a held one would answer the queue behind this
              // approval, and Space is what a message begun here would type first.
              onKeyDown={(event) => {
                if ((event.key === 'Enter' && event.repeat) || event.key === ' ')
                  event.preventDefault();
              }}
              onKeyUp={(event) => {
                if (event.key === ' ') event.preventDefault();
              }}
              onClick={() => {
                respond(open, 'once');
              }}
            >
              Allow once
              <kbd className="approval-key" aria-hidden="true" />
            </button>
            {forThread && rule?.always && (
              <button
                type="button"
                onClick={() => {
                  respond(open, 'thread');
                }}
              >
                {rule.always}
              </button>
            )}
            <button
              type="button"
              onClick={() => {
                respond(open, 'declined');
              }}
            >
              Decline
            </button>
          </div>
        </div>
      )}
      {waiting > 0 && (
        <p className="approval-waiting">
          {waiting === 1 ? '1 more approval waits' : `${waiting} more approvals wait`} behind this
          one.
        </p>
      )}
    </section>
  );
}

/**
 * What the thread does without asking, each with the way to take it back. A rule shows
 * as taken back on the frame it is clicked; if the host refuses, it shows again.
 */
export function ThreadGrants({
  threadId,
  allowed,
  fail,
}: {
  threadId: string;
  /** The thread's `allowed` rules. */
  allowed: string[];
  fail(error: unknown): void;
}) {
  const actions = useContext(Actions);
  const [revoked, setRevoked] = useState<string[]>([]);
  // A rule the thread is allowed again after a take-back shows again.
  const [seen, setSeen] = useState(allowed);
  if (seen !== allowed) {
    setSeen(allowed);
    setRevoked((current) => current.filter((rule) => allowed.includes(rule)));
  }
  const held = allowed.filter(
    (rule) => Object.hasOwn(RULES, rule) && RULES[rule].holds && !revoked.includes(rule),
  );
  if (!held.length) return null;
  return (
    <ul className="thread-grants" aria-label="Allowed in this thread">
      {held.map((rule) => (
        <li key={rule} data-rule={rule}>
          <span>{RULES[rule].holds}</span>
          <button
            type="button"
            onClick={() => {
              setRevoked((current) => [...current, rule]);
              actions
                .act({ action: 'revoke_grant', id: threadId, rule })
                .catch((error: unknown) => {
                  setRevoked((current) => current.filter((taken) => taken !== rule));
                  fail(error);
                });
            }}
          >
            Ask again
          </button>
        </li>
      ))}
    </ul>
  );
}
