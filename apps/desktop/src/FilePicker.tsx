import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { onBackdropClick, useEscape } from './hooks';
import { imeKey } from './keys';
import type { FileMatch } from './fileSearch';
import { useFileMatches } from './useFileMatches';

const noMatches: FileMatch[] = [];

export function FilePicker({
  cwd,
  host,
  close,
  open,
}: {
  cwd: string;
  /** The host `cwd` is on; `null` for this machine. */
  host: string | null;
  close(): void;
  open(path: string): Promise<void>;
}) {
  const [query, setQuery] = useState('');
  const { paths, matches, error: listError } = useFileMatches(cwd, host, query);
  const [selected, setSelected] = useState(0);
  const [openError, setOpenError] = useState('');
  const error = openError || listError;
  const [opening, setOpening] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const searching = matches?.query !== query;
  const results = searching ? noMatches : matches.results;
  const index = Math.min(selected, Math.max(0, results.length - 1));
  useEscape(true, close);
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    input.current?.focus();
    return () => previous?.focus();
  }, []);
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [index, results]);
  async function choose(path: string) {
    if (opening) return;
    setOpening(true);
    setOpenError('');
    try {
      await open(path);
      close();
    } catch (error) {
      setOpenError(String(error));
    } finally {
      setOpening(false);
    }
  }
  return createPortal(
    <div className="file-picker-overlay" onClick={onBackdropClick(close)}>
      <section
        className="file-picker"
        role="dialog"
        aria-modal="true"
        aria-label="Quick Open"
        onKeyDown={(event) => {
          if (event.key === 'Tab') {
            event.preventDefault();
            input.current?.focus();
          }
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            setSelected(
              (index + (event.key === 'ArrowDown' ? 1 : -1) + results.length) %
                Math.max(results.length, 1),
            );
          }
          if (event.key === 'Enter' && !imeKey(event.nativeEvent) && results[index]) {
            event.preventDefault();
            void choose(results[index].path);
          }
        }}
      >
        <div className="file-picker-input">
          <input
            ref={input}
            role="combobox"
            aria-label="Search workspace files"
            aria-expanded="true"
            aria-controls="file-results"
            aria-activedescendant={results[index] ? `file-result-${index}` : undefined}
            autoComplete="off"
            spellCheck={false}
            placeholder="Search files by name or path…"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setSelected(0);
            }}
          />
          <button aria-label="Close Quick Open" onClick={close}>
            Esc
          </button>
        </div>
        <div className="file-picker-root" title={cwd}>
          {cwd}
        </div>
        {error && <p role="alert">{error}</p>}
        <div
          ref={list}
          className="file-picker-results"
          role="listbox"
          id="file-results"
          aria-label="Workspace files"
          aria-busy={!paths || opening || searching}
        >
          {results.map((result, index) => (
            <div
              role="option"
              id={`file-result-${index}`}
              aria-selected={index === Math.min(selected, results.length - 1)}
              key={result.path}
              onMouseMove={() => setSelected(index)}
              onClick={() => void choose(result.path)}
            >
              <span>{highlight(result)}</span>
            </div>
          ))}
        </div>
        <footer role="status">
          {opening
            ? 'Opening file…'
            : !paths
              ? 'Indexing workspace files…'
              : searching
                ? 'Searching…'
                : !results.length
                  ? 'No matching files'
                  : `${paths.length.toLocaleString()} files · ↑↓ select · Enter open`}
        </footer>
      </section>
    </div>,
    document.body,
  );
}

/** `path` with the characters the query matched marked. */
export function highlight({ path, positions }: FileMatch) {
  const marked = new Set(positions);
  let offset = 0;
  return [...path].map((char) => {
    const index = offset;
    offset += char.length;
    return marked.has(index) ? <mark key={index}>{char}</mark> : char;
  });
}
