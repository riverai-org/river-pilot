import { useContext, useEffect, useRef, useState } from 'react';
import {
  displayAudienceLabel,
  isRemoteShareHost,
  useShareProviders,
  type ShareAudienceKind,
  type ShareImageLeftOut,
} from './artifactShares';
import { Actions, FileHost } from './hooks';
import { InlineDiff } from './InlineDiff';
import { LeftOutImages } from './ShareImages';
import { focusElsewhereInPane } from './splitView';
import type { Item } from './types';
import { midDraft } from './waiting';

/** What an approval asks the user to allow. */
export type ApprovalAsk =
  | { kind: 'command'; command: string; description: string; folder: string }
  | { kind: 'edit'; edits: { path: string; before: string; after: string }[] }
  | {
      kind: 'share';
      target: string;
      targetKind: string;
      title: string;
      providerId: string;
      providerLabel: string;
      provider: string;
      audience: string;
      audienceKind: string;
      audienceLabel: string;
      audienceEmails: string[];
      liveSync: boolean;
      sizeLabel?: string;
      shareId?: string;
      updatesExisting?: boolean;
      existingAudienceKind?: ShareAudienceKind | string;
      existingAudienceLabel?: string;
      audienceWidens?: boolean;
      approvalNote?: string;
      imagesLeftOut?: ShareImageLeftOut[];
    }
  | { kind: 'tool'; name: string; fields: [string, string][] }
  /** A request that names no tool. */
  | { kind: 'text'; text: string };

const str = (value: unknown) => (typeof value === 'string' ? value : '');

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1).replace(/\.0$/, '')} KB`;
  if (bytes < 1024 * 1024 * 1024)
    return `${(bytes / (1024 * 1024)).toFixed(1).replace(/\.0$/, '')} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1).replace(/\.0$/, '')} GB`;
}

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
  if (name === 'share_artifact' && args.op === 'publish') {
    // Read ONLY canonical server-enriched camelCase keys emitted by
    // `artifact_shares::enrich_approval_arguments` (never falling back to raw
    // conflicting aliases from agent JSON).
    const targetRef = str(args.targetRef);
    const targetTitle = str(args.title);
    const targetKind = str(args.targetKind);
    const providerId = str(args.provider);
    const providerLabel = str(args.providerLabel);
    const provider = providerLabel || providerId;
    const audienceKind = str(args.audienceKind);
    const audienceLabel = str(args.audienceLabel);
    const audience =
      audienceLabel || audienceKind
        ? displayAudienceLabel(audienceKind || undefined, audienceLabel || undefined)
        : '';
    const rawEmails = Array.isArray(args.audienceEmails) ? args.audienceEmails : [];
    const audienceEmails = rawEmails.filter(
      (value): value is string => typeof value === 'string' && value.trim().length > 0,
    );
    const liveSync = args.liveSync === true;
    const rawSize = args.sizeBytes;
    const sizeLabel =
      typeof rawSize === 'number' && Number.isFinite(rawSize) && rawSize >= 0
        ? formatBytes(rawSize)
        : undefined;
    const shareId = str(args.shareId);
    const updatesExisting = args.updatesExisting === true;
    const existingAudienceKind = str(args.existingAudienceKind);
    const existingAudienceLabel = str(args.existingAudienceLabel);
    const audienceWidens = args.audienceWidens === true;
    const approvalNote = str(args.approvalNote);
    const imagesLeftOut = (Array.isArray(args.imagesLeftOut) ? args.imagesLeftOut : []).flatMap(
      (value: unknown): ShareImageLeftOut[] => {
        const image = record(value);
        return image
          ? [{ name: str(image.name), alt: str(image.alt), reason: str(image.reason) }]
          : [];
      },
    );
    return {
      kind: 'share',
      target: targetRef,
      targetKind,
      title: targetTitle,
      providerId,
      providerLabel,
      provider,
      audience,
      audienceKind,
      audienceLabel,
      audienceEmails,
      liveSync,
      ...(sizeLabel ? { sizeLabel } : {}),
      ...(shareId ? { shareId } : {}),
      ...(updatesExisting ? { updatesExisting } : {}),
      ...(existingAudienceKind ? { existingAudienceKind } : {}),
      ...(existingAudienceLabel ? { existingAudienceLabel } : {}),
      ...(audienceWidens ? { audienceWidens } : {}),
      ...(approvalNote ? { approvalNote } : {}),
      ...(imagesLeftOut.length > 0 ? { imagesLeftOut } : {}),
    };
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
  if (ask.kind === 'share') return 'Approval needed · share artifact';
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
  share: {
    why: 'Sharing an artifact publishes it outside River Pilot and requires confirmation.',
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
  if (ask.kind === 'share') return ask.title || ask.target || 'share artifact';
  if (ask.kind === 'tool') return ask.name;
  return ask.text.split('\n')[0];
}

function ShareApprovalDetails({
  ask,
  threadId,
  host,
}: {
  ask: Extract<ApprovalAsk, { kind: 'share' }>;
  threadId: string;
  host?: string;
}) {
  const canLookupProviders = !isRemoteShareHost(host);
  const needsLookup = !ask.providerLabel || !ask.audienceKind || !ask.audienceLabel;
  const { providers, loaded, loading } = useShareProviders({
    host,
    threadId,
    enabled: needsLookup && canLookupProviders,
  });
  const matchedProvider = ask.providerId
    ? providers.find((provider) => provider.id === ask.providerId)
    : providers[0];

  const resolvedProvider =
    ask.providerLabel ||
    matchedProvider?.label ||
    ask.providerId ||
    (needsLookup && canLookupProviders && (!loaded || loading) ? 'Checking…' : 'Default provider');
  const resolvedAudienceKind = ask.audienceKind || matchedProvider?.audienceKind || '';
  const resolvedAudienceLabel =
    ask.audienceLabel ||
    (matchedProvider && (!ask.audienceKind || ask.audienceKind === matchedProvider.audienceKind)
      ? matchedProvider.audienceLabel
      : '');
  const resolvedAudience =
    resolvedAudienceLabel || resolvedAudienceKind
      ? displayAudienceLabel(resolvedAudienceKind || undefined, resolvedAudienceLabel || undefined)
      : canLookupProviders
        ? 'Checking…'
        : 'Default audience';
  const isPublicLink = resolvedAudienceKind === 'anyone_with_link';
  const existingAudience =
    ask.existingAudienceLabel || ask.existingAudienceKind
      ? displayAudienceLabel(
          ask.existingAudienceKind || undefined,
          ask.existingAudienceLabel || undefined,
        )
      : '';
  const audienceChanged =
    Boolean(existingAudience) &&
    (ask.existingAudienceKind !== resolvedAudienceKind || existingAudience !== resolvedAudience);

  return (
    <dl className="approval-fields approval-share">
      {(ask.title || ask.target) && (
        <div>
          <dt>Target</dt>
          <dd>
            {ask.title && <span>{ask.title}</span>}
            {ask.target && ask.target !== ask.title && (
              <code className="approval-share-ref">{ask.target}</code>
            )}
            {ask.targetKind && <span className="approval-share-kind">{ask.targetKind}</span>}
          </dd>
        </div>
      )}
      {ask.updatesExisting && (
        <div>
          <dt>Update</dt>
          <dd>
            <span
              className={
                ask.audienceWidens
                  ? 'share-audience-badge share-audience-warning'
                  : 'share-audience-badge'
              }
              data-audience-widens={ask.audienceWidens ? 'true' : 'false'}
            >
              {ask.approvalNote || 'Updates an existing share'}
            </span>
            {audienceChanged && <span className="muted">Previously {existingAudience}</span>}
          </dd>
        </div>
      )}
      <div>
        <dt>Provider</dt>
        <dd>{resolvedProvider}</dd>
      </div>
      <div>
        <dt>Audience</dt>
        <dd>
          <span
            className={
              isPublicLink || ask.audienceWidens
                ? 'share-audience-badge share-audience-warning'
                : 'share-audience-badge'
            }
            data-audience={resolvedAudienceKind || undefined}
          >
            {resolvedAudience}
          </span>
          {ask.audienceEmails.length > 0 && (
            <span className="muted">{ask.audienceEmails.join(', ')}</span>
          )}
        </dd>
      </div>
      <div>
        <dt>Sync</dt>
        <dd>
          {ask.liveSync ? (
            <span className="share-live-pill" data-live-share="true">
              <span className="share-live-dot" aria-hidden="true" />
              <span>Live sync</span>
            </span>
          ) : (
            <span>Snapshot</span>
          )}
        </dd>
      </div>
      {ask.sizeLabel && (
        <div>
          <dt>Size</dt>
          <dd>{ask.sizeLabel}</dd>
        </div>
      )}
      {ask.imagesLeftOut && (
        <div>
          <dt>Images</dt>
          <dd>
            <LeftOutImages images={ask.imagesLeftOut} />
          </dd>
        </div>
      )}
    </dl>
  );
}

function Asked({ ask, threadId, host }: { ask: ApprovalAsk; threadId: string; host?: string }) {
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
  if (ask.kind === 'share') {
    return <ShareApprovalDetails ask={ask} threadId={threadId} host={host} />;
  }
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
  host,
  items,
  fail,
  takeFocus = true,
  forThread = false,
}: {
  threadId: string;
  /** The host owning `threadId`; falls back to `FileHost` context when omitted. */
  host?: string;
  /** The thread's pending approvals, oldest first. */
  items: Item[];
  fail(error: unknown): void;
  /** Whether the thread's daemon can allow a rule for the rest of the thread. */
  forThread?: boolean;
  /** Whether the open approval may take keyboard focus: not in a split's unfocused pane. */
  takeFocus?: boolean;
}) {
  const actions = useContext(Actions);
  const contextHost = useContext(FileHost);
  const effectiveHost = host ?? contextHost ?? undefined;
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
          <Asked ask={ask} threadId={threadId} host={effectiveHost} />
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
