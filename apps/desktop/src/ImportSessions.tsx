import { useState } from 'react';
import { imeKey } from './keys';
import type { ImportCandidate } from './types';

const PAGE_SIZE = 100;

export function ImportSessions({
  candidates,
  disabled,
  importSession,
}: {
  candidates: ImportCandidate[];
  disabled: boolean;
  importSession(candidate: ImportCandidate): void;
}) {
  const [query, setQuery] = useState('');
  const [limit, setLimit] = useState(PAGE_SIZE);
  const search = query.trim().toLocaleLowerCase();
  const matches = candidates.filter((candidate) =>
    [candidate.title, candidate.source, candidate.path].some((value) =>
      value.toLocaleLowerCase().includes(search),
    ),
  );
  return (
    <details className="import-sessions">
      <summary>Import a session ({candidates.length})</summary>
      <input
        type="search"
        aria-label="Search sessions"
        placeholder="Search title, provider, or path…"
        value={query}
        onChange={(event) => {
          setQuery(event.target.value);
          setLimit(PAGE_SIZE);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter' && !imeKey(event.nativeEvent)) event.preventDefault();
        }}
      />
      <p className="import-count" role="status">
        {matches.length
          ? `${Math.min(limit, matches.length)} of ${matches.length} sessions`
          : 'No matching sessions'}
      </p>
      <ul>
        {matches.slice(0, limit).map((candidate) => (
          <li key={candidate.path}>
            <button
              type="button"
              disabled={disabled}
              title={candidate.path}
              onClick={() => {
                importSession(candidate);
              }}
            >
              <small className="import-source">{candidate.source}</small>
              <span>{candidate.title}</span>
              <small>{candidate.modified.slice(0, 16).replace('T', ' ')}</small>
            </button>
          </li>
        ))}
      </ul>
      {matches.length > limit && (
        <button type="button" onClick={() => setLimit(limit + PAGE_SIZE)}>
          Show more ({matches.length - limit} remaining)
        </button>
      )}
    </details>
  );
}
