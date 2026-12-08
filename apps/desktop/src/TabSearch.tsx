import { useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { createPortal, flushSync } from 'react-dom';
import { claimEscape, useDismiss, useEscape } from './hooks';
import { imeKey } from './keys';
import type { WorkspaceTab } from './workspace';

const EDGE = 8;

/** Crisp push-pin glyph in a 20×20 box, shared between pinned tabs and Search tabs. */
export const PIN_ICON = 'M7 4h6l-1 4.5 2.5 2.5v1.5h-4v4.5l-.5.5-.5-.5V12.5h-4V11L8 8.5Z';

export interface TabSearchEntry {
  tab: WorkspaceTab;
  title: string;
  subtitle: string;
  /** SVG path in a 20×20 viewBox. */
  icon: string;
  active?: boolean;
  dirty?: boolean;
  pinned?: boolean;
  /** Additional searchable metadata (full path, URL, kind, summary). */
  searchText: string;
}

export function matchesTabSearch(entry: TabSearchEntry, query: string): boolean {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return true;
  const haystack = `${entry.title}\n${entry.subtitle}\n${entry.searchText}`.toLowerCase();
  return tokens.every((token) => haystack.includes(token));
}

type SearchRow =
  | { key: string; kind: 'open'; entry: TabSearchEntry }
  | { key: string; kind: 'closed'; entry: TabSearchEntry };

/**
 * Google-Chrome-style Search Tabs popover anchored to the tab strip.
 * Filters open and recently closed tabs, supports full keyboard navigation,
 * and allows closing unpinned open tabs inline without dismissing the popover.
 */
export function TabSearch({
  anchor,
  openTabs,
  closedTabs,
  onSelectOpen,
  onCloseOpen,
  onReopenClosed,
  close,
}: {
  anchor: RefObject<HTMLElement | null>;
  openTabs: readonly TabSearchEntry[];
  closedTabs: readonly TabSearchEntry[];
  onSelectOpen(id: string): void;
  onCloseOpen(id: string): void;
  onReopenClosed(tab: WorkspaceTab): void;
  close(): void;
}) {
  const [query, setQuery] = useState('');
  const [selectedKey, setSelectedKey] = useState<string>();
  const popoverRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const picked = useRef(false);

  useDismiss(true, [popoverRef, anchor], close);
  useEscape(true, close);

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    inputRef.current?.focus();
    return () => {
      if (!picked.current && previous?.isConnected) {
        previous.focus({ preventScroll: true });
      }
    };
  }, []);

  useLayoutEffect(() => {
    const element = popoverRef.current;
    if (!element) return;
    const place = () => {
      element.style.left = '0px';
      element.style.top = '0px';
      element.style.maxHeight = `${Math.max(180, window.innerHeight - 2 * EDGE)}px`;
      const { width, height } = element.getBoundingClientRect();
      const box = anchor.current?.getBoundingClientRect();
      const hasAnchor = !!box && (box.width > 0 || box.height > 0);
      const rightEdge = hasAnchor ? box.right : window.innerWidth - EDGE;
      const topAnchor = hasAnchor ? box.bottom + 4 : 44;
      const left = Math.max(EDGE, Math.min(rightEdge - width, window.innerWidth - width - EDGE));
      const top =
        topAnchor + height <= window.innerHeight - EDGE
          ? topAnchor
          : Math.max(EDGE, (hasAnchor ? box.top - 4 : topAnchor) - height);
      element.style.left = `${left}px`;
      element.style.top = `${top}px`;
    };
    place();
    const observer = new ResizeObserver(place);
    observer.observe(element);
    window.addEventListener('resize', place);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', place);
    };
  }, [anchor]);

  const matchedOpen = useMemo(
    () => openTabs.filter((entry) => matchesTabSearch(entry, query)),
    [openTabs, query],
  );
  const matchedClosed = useMemo(
    () => closedTabs.filter((entry) => matchesTabSearch(entry, query)),
    [closedTabs, query],
  );
  const rows = useMemo<SearchRow[]>(
    () => [
      ...matchedOpen.map((entry): SearchRow => ({
        key: `open:${entry.tab.id}`,
        kind: 'open',
        entry,
      })),
      ...matchedClosed.map((entry): SearchRow => ({
        key: `closed:${entry.tab.id}`,
        kind: 'closed',
        entry,
      })),
    ],
    [matchedOpen, matchedClosed],
  );

  const activeIndex = useMemo(() => {
    if (rows.length === 0) return -1;
    if (selectedKey) {
      const idx = rows.findIndex((row) => row.key === selectedKey);
      if (idx >= 0) return idx;
    }
    return 0;
  }, [rows, selectedKey]);
  const activeRow = activeIndex >= 0 ? rows[activeIndex] : undefined;

  useEffect(() => {
    listRef.current
      ?.querySelector('[aria-selected="true"]')
      ?.scrollIntoView?.({ block: 'nearest' });
  }, [activeRow?.key]);

  const choose = (row: SearchRow) => {
    picked.current = true;
    // Unmount the dialog before activating the tab so the newly active editor can take focus.
    flushSync(close);
    if (row.kind === 'open') onSelectOpen(row.entry.tab.id);
    else onReopenClosed(row.entry.tab);
  };

  const closeRow = (id: string, rowIndex: number) => {
    if (activeRow?.key === `open:${id}`) {
      const neighbor = rows[rowIndex + 1] ?? rows[rowIndex - 1];
      setSelectedKey(neighbor?.key);
    }
    onCloseOpen(id);
    inputRef.current?.focus();
  };

  return createPortal(
    <div
      ref={popoverRef}
      className="tab-search"
      role="dialog"
      aria-label="Search tabs"
      onKeyDown={(event) => {
        if (imeKey(event.nativeEvent)) return;
        if (event.key === 'Escape') {
          if (claimEscape(event.nativeEvent)) close();
        } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
          if (rows.length === 0) return;
          event.preventDefault();
          const step = event.key === 'ArrowDown' ? 1 : -1;
          const next = (activeIndex + step + rows.length) % rows.length;
          setSelectedKey(rows[next].key);
        } else if (event.key === 'Home' && rows.length > 0) {
          event.preventDefault();
          setSelectedKey(rows[0].key);
        } else if (event.key === 'End' && rows.length > 0) {
          event.preventDefault();
          setSelectedKey(rows[rows.length - 1].key);
        } else if (event.key === 'Enter' && activeRow) {
          event.preventDefault();
          choose(activeRow);
        }
      }}
    >
      <div className="tab-search-input">
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <circle cx="7" cy="7" r="4.25" fill="none" stroke="currentColor" strokeWidth="1.3" />
          <path
            d="m10.25 10.25 3.25 3.25"
            stroke="currentColor"
            strokeWidth="1.3"
            strokeLinecap="round"
          />
        </svg>
        <input
          ref={inputRef}
          role="combobox"
          aria-label="Search tabs"
          aria-expanded="true"
          aria-controls="tab-search-list"
          aria-activedescendant={activeRow ? `tab-search-row-${activeIndex}` : undefined}
          autoComplete="off"
          spellCheck={false}
          placeholder="Search tabs…"
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setSelectedKey(undefined);
          }}
        />
        <kbd>Esc</kbd>
      </div>
      <div
        ref={listRef}
        className="tab-search-list"
        id="tab-search-list"
        role="listbox"
        aria-label="Tabs"
      >
        {matchedOpen.length > 0 && (
          <div role="group" aria-labelledby="tab-search-open-heading">
            <div className="tab-search-heading" id="tab-search-open-heading">
              Open Tabs
            </div>
            {matchedOpen.map((entry, idx) => {
              const row = rows[idx];
              return (
                <div
                  key={row.key}
                  id={`tab-search-row-${idx}`}
                  role="option"
                  aria-selected={idx === activeIndex}
                  className={`tab-search-row${entry.active ? ' active' : ''}${entry.pinned ? ' pinned' : ''}`}
                  onMouseMove={() => {
                    if (activeRow?.key !== row.key) setSelectedKey(row.key);
                  }}
                  onClick={() => choose(row)}
                >
                  <svg className="tab-search-icon" viewBox="0 0 20 20" aria-hidden="true">
                    <path d={entry.icon} />
                  </svg>
                  <span className="tab-search-meta">
                    <span className="tab-search-title">
                      <span>{entry.title}</span>
                      {entry.dirty && (
                        <span className="tab-search-dirty" aria-label="Unsaved changes">
                          ●
                        </span>
                      )}
                    </span>
                    {entry.subtitle && (
                      <span className="tab-search-subtitle">{entry.subtitle}</span>
                    )}
                  </span>
                  {entry.pinned ? (
                    <span className="tab-search-pin" aria-label="Pinned" title="Pinned tab">
                      <svg viewBox="0 0 20 20" aria-hidden="true">
                        <path d={PIN_ICON} />
                      </svg>
                    </span>
                  ) : (
                    <button
                      type="button"
                      className="tab-search-close"
                      aria-label={`Close ${entry.title}`}
                      title="Close tab"
                      tabIndex={-1}
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={(event) => {
                        event.stopPropagation();
                        closeRow(entry.tab.id, idx);
                      }}
                    >
                      <svg viewBox="0 0 8 8" aria-hidden="true">
                        <path d="M1 1l6 6M7 1 1 7" />
                      </svg>
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        )}
        {matchedClosed.length > 0 && (
          <div role="group" aria-labelledby="tab-search-closed-heading">
            <div className="tab-search-heading" id="tab-search-closed-heading">
              Recently Closed
            </div>
            {matchedClosed.map((entry, idx) => {
              const rowIndex = matchedOpen.length + idx;
              const row = rows[rowIndex];
              return (
                <div
                  key={row.key}
                  id={`tab-search-row-${rowIndex}`}
                  role="option"
                  aria-selected={rowIndex === activeIndex}
                  className="tab-search-row closed"
                  onMouseMove={() => {
                    if (activeRow?.key !== row.key) setSelectedKey(row.key);
                  }}
                  onClick={() => choose(row)}
                >
                  <svg className="tab-search-icon" viewBox="0 0 20 20" aria-hidden="true">
                    <path d={entry.icon} />
                  </svg>
                  <span className="tab-search-meta">
                    <span className="tab-search-title">
                      <span>{entry.title}</span>
                    </span>
                    {entry.subtitle && (
                      <span className="tab-search-subtitle">{entry.subtitle}</span>
                    )}
                  </span>
                </div>
              );
            })}
          </div>
        )}
        {rows.length === 0 && <p className="tab-search-empty">No matching tabs.</p>}
      </div>
    </div>,
    document.body,
  );
}
