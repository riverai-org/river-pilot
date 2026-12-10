import { memo, useLayoutEffect, useRef, useState } from 'react';
import {
  ContentContextMenu,
  registerDiffCopy,
  type ContentContextMenuHandle,
} from './ContentContextMenu';
import { DocumentQuote, quoteInMessage, type QuoteTarget } from './QuoteSelection';
import { useThreadDiff } from './threadDiffs';
import type { FileDiff, Thread, ThreadDiff } from './types';

function formatFileDiff(file: FileDiff): string {
  return file.hunks
    .map(
      (hunk) =>
        `@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@\n${hunk.lines.join('\n')}`,
    )
    .join('\n');
}

/** Lines drawn open before the files after them start closed. */
const OPEN_LINES = 1500;

const unavailable: Record<Extract<ThreadDiff, { state: 'unavailable' }>['reason'], string> = {
  owner_offline: 'This thread’s host is offline. Its changes show when the host is back.',
  unsupported: 'This thread’s host runs an older River Pilot that cannot show changes.',
  no_workspace: 'This thread’s folder is not on this machine.',
  not_a_repository: 'This thread’s folder is not a Git repository.',
};

const statusLabel: Partial<Record<FileDiff['status'], string>> = {
  added: 'Added',
  deleted: 'Deleted',
  renamed: 'Renamed',
};

const count = (value: number, unit: string) =>
  `${value.toLocaleString()} ${unit}${value === 1 ? '' : 's'}`;

function Counts({ file }: { file: Pick<FileDiff, 'added' | 'removed'> }) {
  return (
    <>
      {file.added > 0 && (
        <span className="changes-added" aria-label={`${count(file.added, 'line')} added`}>
          +{file.added.toLocaleString()}
        </span>
      )}
      {file.removed > 0 && (
        <span className="changes-removed" aria-label={`${count(file.removed, 'line')} removed`}>
          −{file.removed.toLocaleString()}
        </span>
      )}
    </>
  );
}

/** The files that start open: every file until `OPEN_LINES` lines are drawn. */
export function openByDefault(files: readonly FileDiff[]): Set<string> {
  const open = new Set<string>();
  let lines = 0;
  for (const file of files) {
    if (lines > OPEN_LINES) break;
    open.add(file.path);
    for (const hunk of file.hunks) lines += hunk.lines.length;
  }
  return open;
}

/**
 * A thread's Changes tab: the files it changed and each file's diff against
 * the thread's base. Read only.
 */
export function ThreadChanges({
  thread,
  active,
  quoteTarget,
}: {
  thread: Thread;
  active: boolean;
  quoteTarget?: QuoteTarget;
}) {
  // A turn that ends, or a new folder, may have changed the checkout.
  // A thread its host has not confirmed is read once it is.
  const { diff, failed } = useThreadDiff(
    thread.id,
    active && !thread.provisional,
    `${thread.status} ${thread.cwd}`,
  );
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  const [selected, setSelected] = useState<string>();
  const sections = useRef(new Map<string, HTMLElement>());
  const diffs = useRef<HTMLDivElement>(null);
  const contentMenu = useRef<ContentContextMenuHandle>(null);
  const files = diff?.state === 'ready' ? diff.files : undefined;
  const [defaults, setDefaults] = useState({ files, open: openByDefault(files ?? []) });
  if (defaults.files !== files) setDefaults({ files, open: openByDefault(files ?? []) });

  if (!diff)
    return (
      <p className="document-body muted" role="status">
        {failed ? 'Changes could not be read.' : 'Loading changes…'}
      </p>
    );
  if (diff.state === 'unavailable')
    return (
      <p className="document-body muted" role="status">
        {unavailable[diff.reason]}
      </p>
    );
  const against = diff.base.name ? (
    <>
      against <code>{diff.base.name}</code>
    </>
  ) : (
    'since the last commit'
  );
  if (diff.files.length === 0)
    return (
      <p className="document-body muted" role="status">
        No changes {against}.
      </p>
    );
  const isOpen = (path: string) => toggled[path] ?? defaults.open.has(path);
  const show = (path: string) => {
    setSelected(path);
    setToggled((current) => ({ ...current, [path]: true }));
    sections.current.get(path)?.scrollIntoView({ block: 'start' });
  };
  const total = diff.files.reduce(
    (sum, file) => ({ added: sum.added + file.added, removed: sum.removed + file.removed }),
    { added: 0, removed: 0 },
  );
  return (
    <div className="changes">
      <div className="changes-summary">
        <span>
          {diff.truncated ? 'The first ' : ''}
          {count(diff.files.length, 'file')} {against}
        </span>
        <Counts file={total} />
        {failed && <span className="changes-stale">Not refreshed</span>}
      </div>
      <div className="changes-body">
        <nav className="changes-files" aria-label="Changed files">
          {diff.files.map((file) => {
            const slash = file.path.lastIndexOf('/');
            return (
              <button
                key={file.path}
                type="button"
                title={file.path}
                aria-current={selected === file.path || undefined}
                onClick={() => {
                  show(file.path);
                }}
              >
                <span className="changes-file-name">
                  {file.path.slice(slash + 1)}
                  {slash > 0 && <span> {file.path.slice(0, slash)}</span>}
                </span>
                <Counts file={file} />
              </button>
            );
          })}
        </nav>
        <div
          className="changes-diffs"
          ref={diffs}
          onContextMenu={(event) => contentMenu.current?.handleContextMenu(event)}
        >
          {diff.files.map((file) => (
            <FileSection
              key={file.path}
              file={file}
              open={isOpen(file.path)}
              toggle={(open) => setToggled((current) => ({ ...current, [file.path]: open }))}
              anchor={(element) => {
                if (element) sections.current.set(file.path, element);
                else sections.current.delete(file.path);
              }}
            />
          ))}
        </div>
        <DocumentQuote scroller={diffs} target={quoteTarget} />
        <ContentContextMenu
          ref={contentMenu}
          scroller={diffs}
          quote={quoteTarget ? (text) => quoteInMessage(quoteTarget.threadId, text) : undefined}
          quoteDisabled={quoteTarget?.locked ?? true}
          label="Diff actions"
        />
      </div>
    </div>
  );
}

function FileSection({
  file,
  open,
  toggle,
  anchor,
}: {
  file: FileDiff;
  open: boolean;
  toggle(open: boolean): void;
  anchor(element: HTMLElement | null): void;
}) {
  return (
    <section className="changes-file" ref={anchor} aria-label={file.path}>
      <button
        type="button"
        className="changes-file-header"
        aria-expanded={open}
        onClick={() => {
          toggle(!open);
        }}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true">
          <path d={open ? 'm4 6 4 4 4-4' : 'm6 4 4 4-4 4'} />
        </svg>
        <span className="changes-file-path">
          {file.oldPath ? `${file.oldPath} → ${file.path}` : file.path}
        </span>
        {statusLabel[file.status] && (
          <span className="changes-status">{statusLabel[file.status]}</span>
        )}
        <Counts file={file} />
      </button>
      {open && <FileBody file={file} />}
    </section>
  );
}

const FileBody = memo(function FileBody({ file }: { file: FileDiff }) {
  const diffRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!diffRef.current || file.content !== 'text' || file.hunks.length === 0) return;
    return registerDiffCopy(diffRef.current, () => formatFileDiff(file));
  }, [file]);
  if (file.content !== 'text' || file.hunks.length === 0)
    return (
      <p className="changes-note">
        {file.content === 'binary'
          ? 'Binary file.'
          : file.content === 'too_large'
            ? 'Too large to show here.'
            : 'No text changed.'}
      </p>
    );
  return (
    <div className="changes-diff" ref={diffRef}>
      <div className="changes-lines">
        {file.hunks.map((hunk) => {
          let before = hunk.oldStart;
          let after = hunk.newStart;
          return (
            <div key={`${hunk.oldStart}:${hunk.newStart}`} role="group">
              <div className="changes-hunk">
                @@ −{hunk.oldStart},{hunk.oldLines} +{hunk.newStart},{hunk.newLines} @@
              </div>
              {hunk.lines.map((line, index) => {
                const sign = line[0];
                const old = sign === '+' ? undefined : before++;
                const current = sign === '-' ? undefined : after++;
                return (
                  <div
                    key={index}
                    className="changes-line"
                    data-change={sign === '+' ? 'added' : sign === '-' ? 'removed' : undefined}
                  >
                    <span className="changes-number">{old}</span>
                    <span className="changes-number">{current}</span>
                    <span className="changes-sign">{sign === ' ' ? '' : sign}</span>
                    <code>{line.slice(1)}</code>
                  </div>
                );
              })}
            </div>
          );
        })}
      </div>
    </div>
  );
});
