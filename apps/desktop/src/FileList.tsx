import { Fzf, extendedMatch } from 'fzf';
import { Fragment, useRef, useState, type ReactNode } from 'react';
import { useDismiss } from './hooks';
import { imeKey } from './keys';
import './fileList.css';

/** `id` is a stable preference key. `value` sorts independently of the cell's display. */
export interface FileColumn<T> {
  id: string;
  label: string;
  value(row: T): string | number | undefined;
  cell(row: T): ReactNode;
  width?: string;
  descending?: boolean;
}

/** A searchable document index. Search covers `searchText`, even for hidden columns.
 * `section` moves a row to a collapsed secondary list, e.g. Trash. `detail` spans the row.
 * Give each view its own `preferenceKey`; `defaultSort` names one of its columns.
 */
export interface FileListProps<T> {
  label: string;
  rows: readonly T[];
  columns: FileColumn<T>[];
  preferenceKey: string;
  defaultSort: string;
  rowKey(row: T): string;
  rowLabel(row: T): string;
  searchText(row: T): string;
  open(row: T): void;
  toolbar?: ReactNode;
  summary?(matches: T[]): ReactNode;
  actions?(row: T): ReactNode;
  detail?(row: T): ReactNode;
  section?(row: T): string | undefined;
  empty: ReactNode;
}

const collate = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

export function FileList<T>(p: FileListProps<T>) {
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState(p.defaultSort);
  const column = p.columns.find((c) => c.id === sort)!;
  const [desc, setDesc] = useState(!!column.descending);
  const [byScore, setByScore] = useState(true);
  const [hidden, setHidden] = useState(() =>
    (localStorage.getItem(p.preferenceKey) ?? '').split(','),
  );
  const visible = p.columns.filter((c) => !hidden.includes(c.id));
  const [choosing, setChoosing] = useState(false);
  const picker = useRef<HTMLDivElement>(null);
  useDismiss(choosing, picker, () => setChoosing(false));
  const term = query.trim();
  const matches = [...p.rows].sort((a, b) => {
    const x = column.value(a);
    const y = column.value(b);
    if (x === undefined || y === undefined)
      return Number(x === undefined) - Number(y === undefined);
    return (
      (desc ? -1 : 1) *
      (typeof x === 'number' && typeof y === 'number'
        ? x - y
        : collate.compare(String(x), String(y)))
    );
  });
  const ranked = term
    ? new Fzf(
        matches.map((row) => ({ row, text: p.searchText(row) })),
        {
          selector: (entry) => entry.text,
          match: extendedMatch,
          casing: 'case-insensitive',
          sort: byScore,
        },
      )
        .find(term)
        .map(({ item }) => item.row)
    : matches;
  const groups = new Map<string, T[]>([['', []]]);
  for (const row of ranked) {
    const group = p.section?.(row) ?? '';
    if (!groups.has(group)) groups.set(group, []);
    groups.get(group)!.push(row);
  }
  const direction = term && byScore ? undefined : desc ? 'descending' : 'ascending';
  const table = (rows: T[], label: string) => (
    <div className="file-list-scroll">
      <table className="file-list-table" aria-label={label}>
        <thead>
          <tr>
            {visible.map((c) => (
              <th
                key={c.id}
                scope="col"
                style={{ width: c.width }}
                aria-sort={sort === c.id ? direction : undefined}
              >
                <button
                  onClick={() => {
                    setSort(c.id);
                    setDesc(c.id === sort ? !desc : !!c.descending);
                    setByScore(false);
                  }}
                >
                  {c.label}
                </button>
              </th>
            ))}
            {p.actions && <th scope="col" aria-label="Actions" style={{ width: 30 }} />}
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => {
            const detail = p.detail?.(row);
            return (
              <Fragment key={p.rowKey(row)}>
                <tr
                  className="file-list-entry"
                  tabIndex={0}
                  aria-label={p.rowLabel(row)}
                  onClick={() => p.open(row)}
                  onKeyDown={(e) => {
                    if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                      e.preventDefault();
                      p.open(row);
                    }
                  }}
                >
                  {visible.map((c) => (
                    <td key={c.id} data-column={c.id}>
                      {c.cell(row)}
                    </td>
                  ))}
                  {p.actions && (
                    <td className="file-list-actions" onClick={(e) => e.stopPropagation()}>
                      {p.actions(row)}
                    </td>
                  )}
                </tr>
                {detail && (
                  <tr>
                    <td colSpan={visible.length + Number(!!p.actions)}>{detail}</td>
                  </tr>
                )}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </div>
  );
  return (
    <div className="file-list">
      <div className="index-filters">
        <div className="file-list-search">
          <input
            aria-label={`Search ${p.label.toLowerCase()}`}
            type="search"
            placeholder={`Search ${p.label.toLowerCase()}…`}
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setByScore(true);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape' && query && !imeKey(e.nativeEvent)) {
                e.preventDefault();
                e.stopPropagation();
                setQuery('');
              }
            }}
          />
          {query && (
            <button
              aria-label="Clear search"
              onClick={() => {
                setQuery('');
              }}
            >
              ×
            </button>
          )}
        </div>
        {p.toolbar}
        <div className="file-list-picker" ref={picker}>
          <button
            aria-label="Choose columns"
            title="Choose columns"
            aria-expanded={choosing}
            onClick={() => {
              setChoosing(!choosing);
            }}
          >
            <svg viewBox="0 0 20 20" aria-hidden="true">
              <path d="M2.5 6h8m4 0h3M2.5 14h3m4 0h8" />
              <circle cx="12.5" cy="6" r="2" />
              <circle cx="7.5" cy="14" r="2" />
            </svg>
          </button>
          {choosing && (
            <fieldset className="context-menu" aria-label="Columns">
              {p.columns.map((c) => (
                <label key={c.id}>
                  <input
                    type="checkbox"
                    checked={!hidden.includes(c.id)}
                    disabled={visible.length === 1 && visible[0] === c}
                    onChange={() => {
                      const next = hidden.includes(c.id)
                        ? hidden.filter((id) => id !== c.id)
                        : [...hidden, c.id];
                      localStorage.setItem(p.preferenceKey, next.join(','));
                      setHidden(next);
                    }}
                  />
                  {c.label}
                </label>
              ))}
            </fieldset>
          )}
        </div>
      </div>
      {p.summary?.(groups.get('')!)}
      {Array.from(groups, ([group, rows]) =>
        group ? (
          <details key={group} className="file-list-section">
            <summary>
              {group} ({rows.length})
            </summary>
            {table(rows, group)}
          </details>
        ) : (
          <Fragment key="">{table(rows, p.label)}</Fragment>
        ),
      )}
      {!ranked.length && (
        <p className="muted" role="status">
          {term ? `No ${p.label.toLowerCase()} match.` : p.empty}
        </p>
      )}
    </div>
  );
}
