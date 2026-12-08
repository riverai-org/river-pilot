import {
  memo,
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from 'react';

export interface OutlineHeading {
  id: string;
  text: string;
  /** Normalized depth starting at 0 for the highest heading level present. */
  depth: number;
  level: number;
}

/** Minimum headings required before the auto-outline rail appears. */
export const MIN_OUTLINE_HEADINGS = 3;

/** Collects navigable h1–h3 headings inside `root`, skipping headings inside tables or code blocks. */
export function collectHeadings(root: HTMLElement): OutlineHeading[] {
  for (const stale of root.querySelectorAll<HTMLElement>('[data-outline-id]')) {
    delete stale.dataset.outlineId;
  }
  const nodes = [...root.querySelectorAll<HTMLElement>('h1, h2, h3')].filter(
    (heading) => !heading.closest('table, pre, .document-outline'),
  );
  const raw: { node: HTMLElement; text: string; level: number }[] = [];
  for (const node of nodes) {
    const text = (node.textContent ?? '').replace(/\s+/g, ' ').trim();
    if (!text) continue;
    const level = Number(node.tagName.slice(1));
    raw.push({ node, text, level });
  }
  if (raw.length === 0) return [];
  const minLevel = Math.min(...raw.map((entry) => entry.level));
  return raw.map((entry, index) => {
    const id = `doc-heading-${index}`;
    entry.node.dataset.outlineId = id;
    return {
      id,
      text: entry.text,
      level: entry.level,
      depth: Math.max(0, entry.level - minLevel),
    };
  });
}

function sameHeadings(a: readonly OutlineHeading[], b: readonly OutlineHeading[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].id !== b[i].id || a[i].text !== b[i].text || a[i].depth !== b[i].depth) return false;
  }
  return true;
}

/**
 * Wraps any rendered Markdown preview (Brief, Plan, Markdown file, or opened Reply) with a
 * responsive auto-generated Outline rail on wide viewports when the document has ≥3 headings.
 */
export const DocumentReaderLayout = memo(function DocumentReaderLayout({
  scroller,
  contentKey,
  outlineOpen = true,
  onToggleOutline,
  children,
}: {
  scroller: RefObject<HTMLElement | null>;
  /** Changes when the document source updates, prompting a fresh heading scan. */
  contentKey?: string | number;
  outlineOpen?: boolean;
  onToggleOutline?: (open: boolean) => void;
  children: ReactNode;
}) {
  const [headings, setHeadings] = useState<OutlineHeading[]>([]);
  const [activeId, setActiveId] = useState<string>('');
  const [collapsed, setCollapsed] = useState(false);
  const [wide, setWide] = useState(false);
  const shellRef = useRef<HTMLDivElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const reopenRef = useRef<HTMLButtonElement>(null);
  const pendingFocusRef = useRef(false);
  const raf = useRef<number>(0);

  const isOpen = onToggleOutline ? outlineOpen : !collapsed;
  const setOpen = (next: boolean) => {
    pendingFocusRef.current = true;
    if (onToggleOutline) onToggleOutline(next);
    else setCollapsed(!next);
  };

  useEffect(() => {
    if (!pendingFocusRef.current) return;
    pendingFocusRef.current = false;
    if (isOpen) toggleRef.current?.focus({ preventScroll: true });
    else reopenRef.current?.focus({ preventScroll: true });
  }, [isOpen]);

  useEffect(() => {
    const shell = shellRef.current;
    const root = scroller.current;
    if (!shell || !root) return;
    const measure = () => {
      // Skip hidden tabs (`display: none`) so background tabs neither rerender nor flash on switch.
      if (shell.clientWidth === 0 || root.clientWidth === 0) return;
      setWide(shell.clientWidth >= 1020);
      const style = getComputedStyle(root);
      const pad = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
      const available = Math.max(0, root.clientWidth - pad);
      if (available > 0) root.style.setProperty('--doc-available-width', `${available}px`);
    };
    const frame = requestAnimationFrame(measure);
    const observer = new ResizeObserver(measure);
    observer.observe(shell);
    observer.observe(root);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      root.style.removeProperty('--doc-available-width');
    };
  }, [scroller]);

  const scan = useCallback(() => {
    const root = scroller.current;
    if (!root) return;
    const found = collectHeadings(root);
    setHeadings((previous) => (sameHeadings(previous, found) ? previous : found));
    setActiveId((previous) => {
      if (found.length === 0) return '';
      if (found.some((entry) => entry.id === previous)) return previous;
      return found[0].id;
    });
  }, [scroller]);

  useEffect(() => {
    const root = scroller.current;
    if (!root) return;
    const frame = requestAnimationFrame(scan);
    const observer = new MutationObserver(() => {
      cancelAnimationFrame(raf.current);
      raf.current = requestAnimationFrame(scan);
    });
    observer.observe(root, { childList: true, subtree: true, characterData: true });
    return () => {
      cancelAnimationFrame(frame);
      cancelAnimationFrame(raf.current);
      observer.disconnect();
    };
  }, [scroller, contentKey, scan]);

  const hasOutline = headings.length >= MIN_OUTLINE_HEADINGS;

  useEffect(() => {
    const root = scroller.current;
    if (!root || !hasOutline) return;
    let pending = 0;
    const updateActive = () => {
      pending = 0;
      const nodes = root.querySelectorAll<HTMLElement>('[data-outline-id]');
      if (nodes.length === 0) return;
      // When scrolled all the way to the bottom, highlight the last heading even if it sits below the threshold.
      if (
        root.scrollHeight > root.clientHeight + 2 &&
        root.scrollTop + root.clientHeight >= root.scrollHeight - 2
      ) {
        const last = nodes[nodes.length - 1]?.dataset.outlineId ?? headings.at(-1)?.id ?? '';
        setActiveId((previous) => (previous === last ? previous : last));
        return;
      }
      const rootTop = root.getBoundingClientRect().top;
      const threshold = rootTop + 56;
      let current = headings[0]?.id ?? '';
      for (const node of nodes) {
        if (node.getBoundingClientRect().top <= threshold) {
          current = node.dataset.outlineId ?? current;
        } else {
          break;
        }
      }
      setActiveId((previous) => (previous === current ? previous : current));
    };
    const onScroll = () => {
      if (!pending) pending = requestAnimationFrame(updateActive);
    };
    const initial = requestAnimationFrame(updateActive);
    root.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      cancelAnimationFrame(initial);
      if (pending) cancelAnimationFrame(pending);
      root.removeEventListener('scroll', onScroll);
    };
  }, [scroller, hasOutline, headings]);

  const jumpTo = (id: string) => {
    const root = scroller.current;
    if (!root) return;
    const target = root.querySelector<HTMLElement>(`[data-outline-id="${id}"]`);
    if (!target) return;
    const offset =
      target.getBoundingClientRect().top - root.getBoundingClientRect().top + root.scrollTop - 16;
    const reduced = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    if (typeof root.scrollTo === 'function') {
      root.scrollTo({ top: Math.max(0, offset), behavior: reduced ? 'auto' : 'smooth' });
    } else {
      root.scrollTop = Math.max(0, offset);
    }
    setActiveId(id);
  };

  return (
    <div
      ref={shellRef}
      data-wide={wide ? '' : undefined}
      className={`document-reader-shell${hasOutline ? ' has-outline' : ''}${hasOutline && isOpen ? ' outline-open' : ''}`}
    >
      {hasOutline && isOpen && (
        <nav className="document-outline" aria-label="Document outline" data-find-skip="">
          <div className="document-outline-header">
            <span>Outline</span>
            <button
              ref={toggleRef}
              type="button"
              className="document-outline-toggle"
              aria-label="Hide outline"
              title="Hide outline"
              onClick={() => setOpen(false)}
            >
              <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
                <path
                  d="M7.5 2.5 4 6l3.5 3.5"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.4"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          </div>
          <ol className="document-outline-list">
            {headings.map((heading) => (
              <li key={heading.id} data-depth={heading.depth}>
                <button
                  type="button"
                  className={activeId === heading.id ? 'active' : undefined}
                  aria-current={activeId === heading.id ? 'location' : undefined}
                  title={heading.text}
                  onClick={() => jumpTo(heading.id)}
                >
                  {heading.text}
                </button>
              </li>
            ))}
          </ol>
        </nav>
      )}
      {hasOutline && !isOpen && (
        <div className="document-outline-rail" data-find-skip="">
          <button
            ref={reopenRef}
            type="button"
            className="document-outline-reopen"
            aria-label="Show outline"
            title="Show outline"
            onClick={() => setOpen(true)}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M3 4h10M3 8h7M3 12h9"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
              />
            </svg>
          </button>
        </div>
      )}
      {children}
    </div>
  );
});
