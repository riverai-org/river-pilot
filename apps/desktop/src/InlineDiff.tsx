import { type ReactNode, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { registerDiffCopy } from './ContentContextMenu';

export interface DiffLine {
  kind: 'same' | 'add' | 'del' | 'gap';
  /** The line's text; for a gap, empty. */
  text: string;
}

/** Unchanged lines kept on each side of a change. */
const CONTEXT = 3;
/** Above this many cell comparisons the middle shows as removed then added, not aligned. */
const ALIGN_LIMIT = 250_000;

const lines = (text: string) => (text ? text.replace(/\n$/, '').split('\n') : []);

/**
 * A unified line diff of two texts: removed and added lines with a few
 * unchanged lines around them, and a gap where unchanged lines are left out.
 */
export function diffLines(before: string, after: string): DiffLine[] {
  const a = lines(before);
  const b = lines(after);
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (
    tail < a.length - head &&
    tail < b.length - head &&
    a[a.length - 1 - tail] === b[b.length - 1 - tail]
  )
    tail++;
  const oldMiddle = a.slice(head, a.length - tail);
  const newMiddle = b.slice(head, b.length - tail);
  const all: DiffLine[] = [
    ...a.slice(0, head).map((text) => ({ kind: 'same' as const, text })),
    ...align(oldMiddle, newMiddle),
    ...a.slice(a.length - tail).map((text) => ({ kind: 'same' as const, text })),
  ];
  const near = all.map(() => false);
  all.forEach((line, index) => {
    if (line.kind === 'same') return;
    for (
      let at = Math.max(0, index - CONTEXT);
      at <= Math.min(all.length - 1, index + CONTEXT);
      at++
    )
      near[at] = true;
  });
  // Whether a shown line follows each index, filled from the end in one pass, so a
  // long unchanged tail costs one look per line, not one scan per line.
  const shownAfter = new Array<boolean>(all.length + 1).fill(false);
  for (let index = all.length - 1; index >= 0; index--)
    shownAfter[index] = near[index] || shownAfter[index + 1];
  const shown: DiffLine[] = [];
  all.forEach((line, index) => {
    if (near[index]) shown.push(line);
    else if (shown.length && shown.at(-1)!.kind !== 'gap' && shownAfter[index])
      shown.push({ kind: 'gap', text: '' });
  });
  return shown;
}

/** The changed middle of two line lists, aligned on their longest common subsequence. */
function align(a: string[], b: string[]): DiffLine[] {
  const removed = a.map((text) => ({ kind: 'del' as const, text }));
  const added = b.map((text) => ({ kind: 'add' as const, text }));
  if (!a.length || !b.length || a.length * b.length > ALIGN_LIMIT) return [...removed, ...added];
  const width = b.length + 1;
  const common = new Uint32Array((a.length + 1) * width);
  for (let i = a.length - 1; i >= 0; i--)
    for (let j = b.length - 1; j >= 0; j--)
      common[i * width + j] =
        a[i] === b[j]
          ? common[(i + 1) * width + j + 1] + 1
          : Math.max(common[(i + 1) * width + j], common[i * width + j + 1]);
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) {
    if (a[i] === b[j]) {
      out.push({ kind: 'same', text: a[i] });
      i++;
      j++;
    } else if (common[(i + 1) * width + j] >= common[i * width + j + 1]) out.push(removed[i++]);
    else out.push(added[j++]);
  }
  return [...out, ...removed.slice(i), ...added.slice(j)];
}

const SIGN = { add: '+', del: '−', same: '', gap: '⋯' };

function formatInlineDiff(diff: readonly DiffLine[]): string {
  return diff
    .map((line) =>
      line.kind === 'add'
        ? `+${line.text}`
        : line.kind === 'del'
          ? `-${line.text}`
          : line.kind === 'gap'
            ? '...'
            : ` ${line.text}`,
    )
    .join('\n');
}

/**
 * The change from `before` to `after` as a unified diff. A diff longer than
 * `limit` lines shows its first `limit` and a button for the rest.
 */
export function InlineDiff({
  before,
  after,
  label,
  limit = 8,
}: {
  before: string;
  after: string;
  /** What changed, such as the file's path; shown beside the line counts. */
  label?: ReactNode;
  limit?: number;
}) {
  const [all, setAll] = useState(false);
  const diffRef = useRef<HTMLDivElement>(null);
  const diff = useMemo(() => diffLines(before, after), [before, after]);
  useLayoutEffect(() => {
    if (!diffRef.current || diff.length === 0) return;
    return registerDiffCopy(diffRef.current, () => formatInlineDiff(diff));
  }, [diff]);
  const added = diff.filter((line) => line.kind === 'add').length;
  const removed = diff.filter((line) => line.kind === 'del').length;
  const hidden = diff.length - limit;
  const shown = all || hidden <= 0 ? diff : diff.slice(0, limit);
  return (
    <div className="inline-diff" ref={diffRef}>
      <div className="diff-header">
        {label}
        {added > 0 && <span className="diff-added">+{added}</span>}
        {removed > 0 && <span className="diff-removed">−{removed}</span>}
      </div>
      <div className="diff-lines">
        {shown.map((line, index) => (
          <div key={index} className={`diff-line ${line.kind}`}>
            <span className="diff-sign">{SIGN[line.kind]}</span>
            <code>{line.text}</code>
          </div>
        ))}
      </div>
      {hidden > 0 && (
        <button
          type="button"
          className="diff-more"
          aria-expanded={all}
          onClick={() => {
            setAll(!all);
          }}
        >
          {all ? 'Show fewer lines' : `Show ${hidden} more ${hidden === 1 ? 'line' : 'lines'}`}
        </button>
      )}
    </div>
  );
}
